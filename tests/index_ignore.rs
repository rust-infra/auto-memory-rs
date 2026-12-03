//! Ignore rules apply to indexing scans, not just the watcher.

use std::fs;

use auto_memory::indexing::{IndexOptions, IndexService};
use auto_memory::storage::Store;

#[tokio::test(flavor = "multi_thread")]
async fn reindex_skips_gitignore_and_bmignore_paths() {
    let dir = tempfile::tempdir().expect("dir");
    let vault = dir.path();
    fs::create_dir_all(vault.join("generated")).expect("mkdir");
    fs::create_dir_all(vault.join("published")).expect("mkdir");
    fs::write(vault.join("keep.md"), "# Keep\n").expect("keep");
    fs::write(vault.join("published/note.md"), "# Note\n").expect("note");
    fs::write(vault.join("secret.md"), "# Secret\n").expect("secret");
    fs::write(vault.join("generated/out.md"), "# Out\n").expect("out");
    fs::write(vault.join(".gitignore"), "generated/\n").expect("gitignore");
    fs::write(vault.join(".bmignore"), "secret.md\n").expect("bmignore");

    let mut store = Store::open_in_memory().await.expect("store");
    let project_id = store
        .upsert_project("oracle", "oracle", &vault.to_string_lossy())
        .await
        .expect("project");
    {
        let mut service =
            IndexService::new(&mut store, project_id, vault, IndexOptions::new("oracle"));
        service.full_rebuild().await.expect("rebuild");
    }

    let mut indexed: Vec<String> = store
        .entities(project_id)
        .await
        .expect("entities")
        .into_iter()
        .map(|entity| entity.file_path)
        .collect();
    indexed.sort();
    assert_eq!(indexed, vec!["keep.md", "published/note.md"]);
}
