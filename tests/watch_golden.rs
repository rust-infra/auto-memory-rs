//! Phase 6b: the filesystem watcher drives the incremental index.
//!
//! Covers what the reference watcher provides: debounced coalescing per path,
//! ignored paths never reaching the index, delete/create pairing becoming a move
//! (permalink preserved), removals, and the real `notify` loop end to end.

use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use auto_memory::indexing::{
    ChangeKind, IndexOptions, IndexService, VaultWatcher, shutdown_when, watch_vault,
};
use auto_memory::storage::Store;
mod common;
use common::{Scratch, block_on, fixture};

#[tokio::test(flavor = "multi_thread")]
async fn created_modified_and_deleted_files_follow_the_watch_window() {
    let (_dir, vault, mut store, project_id) = fixture("basic");
    let mut service =
        IndexService::new(&mut store, project_id, &vault, IndexOptions::new("oracle"));
    assert!(service.reconcile().await.expect("initial reconcile").added > 0);
    let mut watcher = VaultWatcher::new(service, &vault).with_window(Duration::from_millis(50));

    fs::write(
        vault.join("notes/watched.md"),
        "# Watched\n\n- [fact] fresh\n",
    )
    .expect("write");
    let start = Instant::now();
    watcher.record_at("notes/watched.md", ChangeKind::Created, start);
    assert_eq!(watcher.pending(), 1);
    assert!(
        watcher.poll(start).await.expect("poll").is_empty(),
        "window open"
    );
    let report = watcher
        .poll(start + Duration::from_millis(60))
        .await
        .expect("poll");
    assert_eq!(report.indexed, 1, "{report:?}");
    assert_eq!(watcher.pending(), 0);

    fs::write(
        vault.join("notes/watched.md"),
        "# Watched\n\n- [fact] changed\n",
    )
    .expect("write");
    watcher.record_at("notes/watched.md", ChangeKind::Modified, start);
    let report = watcher
        .poll(start + Duration::from_millis(60))
        .await
        .expect("poll");
    assert_eq!(report.indexed, 1);

    fs::remove_file(vault.join("notes/watched.md")).expect("remove");
    watcher.record_at("notes/watched.md", ChangeKind::Removed, start);
    let report = watcher
        .poll(start + Duration::from_millis(60))
        .await
        .expect("poll");
    assert_eq!(report.removed, 1, "{report:?}");
    drop(watcher);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_directory_named_like_a_note_does_not_abort_the_batch() {
    // `record` filters by extension, and a directory can end in `.md`. Reading it as a
    // note returned `IsADirectory`, which propagated out of `poll` and ended `watch_vault`.
    let (_dir, vault, mut store, project_id) = fixture("basic");
    let service = IndexService::new(&mut store, project_id, &vault, IndexOptions::new("oracle"));
    let mut watcher = VaultWatcher::new(service, &vault).with_window(Duration::from_millis(20));

    fs::create_dir_all(vault.join("notes/folder.md")).expect("directory");
    let start = Instant::now();
    watcher.record_at("notes/folder.md", ChangeKind::Created, start);
    let report = watcher
        .poll(start + Duration::from_millis(30))
        .await
        .expect("a directory is skipped, not fatal");
    assert_eq!(report.skipped, 1, "{report:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn rename_is_paired_into_a_move() {
    let (_dir, vault, mut store, project_id) = fixture("move");
    let mut service =
        IndexService::new(&mut store, project_id, &vault, IndexOptions::new("oracle"));
    service.reconcile().await.expect("initial reconcile");
    let before = service
        .entity_checksum("notes/simple.md")
        .await
        .expect("checksum")
        .expect("indexed");
    let mut watcher = VaultWatcher::new(service, &vault).with_window(Duration::from_millis(50));

    fs::rename(
        vault.join("notes/simple.md"),
        vault.join("notes/simple-moved.md"),
    )
    .expect("rename");
    let start = Instant::now();
    watcher.record_at("notes/simple.md", ChangeKind::Removed, start);
    watcher.record_at("notes/simple-moved.md", ChangeKind::Created, start);
    let report = watcher
        .poll(start + Duration::from_millis(60))
        .await
        .expect("poll");
    assert_eq!(report.moved, 1, "{report:?}");
    assert_eq!(report.indexed, 0);
    drop(watcher);

    let moved = store
        .entity_by_file_path(project_id, "notes/simple-moved.md")
        .await
        .expect("lookup")
        .expect("moved entity");
    // The move rewrites the destination with the entity's identity (the reference's own
    // move does the same), so the checksum moves with the file while the permalink does not.
    assert_ne!(moved.checksum.as_deref(), Some(before.as_str()));
    assert_eq!(moved.title, "simple", "the title survives the rename");
    assert_eq!(
        moved.permalink.as_deref(),
        Some("oracle/notes/simple"),
        "update_permalinks_on_move=false keeps the permalink"
    );
    assert!(
        store
            .entity_by_file_path(project_id, "notes/simple.md")
            .await
            .expect("lookup")
            .is_none(),
        "the old path must not keep a ghost row"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ignored_paths_never_enter_the_queue_and_non_markdown_files_do() {
    let (_dir, vault, mut store, project_id) = fixture("ignore");
    let service = IndexService::new(&mut store, project_id, &vault, IndexOptions::new("oracle"));
    let mut watcher = VaultWatcher::new(service, &vault).with_window(Duration::from_millis(10));

    fs::write(vault.join("notes/readme.txt"), "plain text\n").expect("non-markdown file");
    for path in [
        ".obsidian/app.json",
        ".hidden.md",
        "node_modules/pkg/readme.md",
        ".#note.md",
        "#note.md#",
    ] {
        watcher.record(path, ChangeKind::Created);
    }
    assert_eq!(watcher.pending(), 0, "no ignored path may be queued");
    watcher.record("notes/readme.txt", ChangeKind::Created);
    assert_eq!(watcher.pending(), 1, "a non-markdown file must be queued");
    let report = watcher.flush().await.expect("flush");
    assert_eq!(report.indexed, 1);
    drop(watcher);
    let entity = store
        .entity_by_file_path(project_id, "notes/readme.txt")
        .await
        .expect("lookup")
        .expect("file entity");
    assert_eq!(entity.note_type, "file");
    assert!(entity.permalink.is_none());
    assert_eq!(
        entity
            .metadata
            .get("content_type")
            .and_then(|value| value.as_str()),
        Some("text/plain")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_non_markdown_move_preserves_the_entity_and_raw_bytes() {
    let (_dir, vault, mut store, project_id) = fixture("move-file-entity");
    let bytes = b"%PDF-1.4\n\xff\xfe\x00binary";
    fs::create_dir_all(vault.join("docs")).expect("docs");
    fs::write(vault.join("docs/report.pdf"), bytes).expect("file");

    let mut service =
        IndexService::new(&mut store, project_id, &vault, IndexOptions::new("oracle"));
    service
        .index_file("docs/report.pdf")
        .await
        .expect("index file entity");
    drop(service);
    let before = store
        .entity_by_file_path(project_id, "docs/report.pdf")
        .await
        .expect("lookup")
        .expect("file entity");

    fs::rename(
        vault.join("docs/report.pdf"),
        vault.join("docs/renamed.pdf"),
    )
    .expect("rename");
    let mut service =
        IndexService::new(&mut store, project_id, &vault, IndexOptions::new("oracle"));
    service
        .move_file("docs/report.pdf", "docs/renamed.pdf")
        .await
        .expect("move file entity");
    drop(service);

    let after = store
        .entity_by_file_path(project_id, "docs/renamed.pdf")
        .await
        .expect("lookup")
        .expect("moved file entity");
    assert_eq!(after.id, before.id);
    assert_eq!(after.note_type, "file");
    assert!(after.permalink.is_none());
    assert_eq!(
        fs::read(vault.join("docs/renamed.pdf")).expect("read"),
        bytes,
        "moving a binary file must never rewrite it as Markdown"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn repeated_events_for_one_path_coalesce() {
    let (_dir, vault, mut store, project_id) = fixture("coalesce");
    let mut service =
        IndexService::new(&mut store, project_id, &vault, IndexOptions::new("oracle"));
    service.reconcile().await.expect("initial reconcile");
    let mut watcher = VaultWatcher::new(service, &vault).with_window(Duration::from_millis(50));

    fs::write(
        vault.join("notes/simple.md"),
        "# Simple Note\n\n- [note] revised\n",
    )
    .expect("write");
    let start = Instant::now();
    watcher.record_at("notes/simple.md", ChangeKind::Created, start);
    watcher.record_at(
        "notes/simple.md",
        ChangeKind::Modified,
        start + Duration::from_millis(5),
    );
    watcher.record_at(
        "notes/simple.md",
        ChangeKind::Modified,
        start + Duration::from_millis(10),
    );
    assert_eq!(watcher.pending(), 1, "one path, one pending entry");
    let report = watcher
        .poll(start + Duration::from_millis(70))
        .await
        .expect("poll");
    assert_eq!(report.indexed, 1, "coalesced into a single write");
}

/// The real `notify` loop: a file written while watching reaches the index.
#[tokio::test(flavor = "multi_thread")]
async fn notify_loop_indexes_a_new_file() {
    let dir = Scratch::new("loop");
    let vault = dir.join("vault");
    let index_path = dir.join("memory.db");
    fs::create_dir_all(&vault).expect("vault");
    let vault_for_watcher = vault.clone();

    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let stop_for_thread = stop.clone();
    let index_for_thread = index_path.clone();
    let (ready, watching) = tokio::sync::oneshot::channel::<()>();
    let handle = std::thread::spawn(move || {
        block_on(async move {
            let mut store = Store::open(&index_for_thread).await.expect("store");
            let project_id = store
                .upsert_project("oracle", "oracle", &vault_for_watcher.to_string_lossy())
                .await
                .expect("project");
            let service = IndexService::new(
                &mut store,
                project_id,
                &vault_for_watcher,
                IndexOptions::new("oracle"),
            );
            let watcher = VaultWatcher::new(service, &vault_for_watcher)
                .with_window(Duration::from_millis(50))
                .with_ready_signal(ready);
            watch_vault(
                watcher,
                shutdown_when(|| stop_for_thread.load(Ordering::Relaxed)),
            )
            .await
            .expect("watch loop")
        })
    });

    // Wait for the loop to be watching rather than sleeping a guess at how long that
    // takes: a write that lands before the OS watch is installed raises no event at all,
    // so the note would be invisible to the watcher, not merely late.
    tokio::time::timeout(Duration::from_secs(10), watching)
        .await
        .expect("the watch loop installs its OS watch")
        .expect("the watch loop is still running");
    fs::write(
        vault.join("note.md"),
        "# Note\n\n- [fact] from the watcher\n",
    )
    .expect("write");

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut indexed = false;
    while Instant::now() < deadline {
        if let Ok(store) = Store::open(&index_path).await
            && let Ok(Some(entity)) = store.entity_by_file_path(1, "note.md").await
        {
            indexed = entity.checksum.is_some();
            if indexed {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::Relaxed);
    let batches = handle.join().expect("watch thread");

    assert!(indexed, "the watcher must index the new note");
    assert!(batches >= 1, "at least one batch applied");
}
