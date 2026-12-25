//! A test's scratch directory made afresh, an earlier run's state gone
//! with it.

use std::path::{Path, PathBuf};
use std::process::Command;

/// `d` made empty, and none of an earlier run's state left either: the
/// part of the shared cache `cache` its documents (each `.tex` file in
/// it) had, removed by `phitex clean` (the persisted graph, the node
/// records, by the document's path). Without it a test run after another
/// in the same target directory loaded the graph the first saved for the
/// same path and text: its "cold" build ran 2 nodes and was in before
/// the test's edit came (`cli::watch_absorbs_an_edit_during_the_cold_build`,
/// 29 of 30 runs after the first on mc).
pub fn dir(d: &Path, cache: &Path) {
    let mut docs: Vec<PathBuf> = Vec::new();
    let mut dirs = vec![d.to_path_buf()];
    while let Some(x) = dirs.pop() {
        for e in std::fs::read_dir(&x).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "tex") {
                docs.push(p);
            }
        }
    }
    for p in docs {
        let (Some(at), Some(file)) = (p.parent(), p.file_name()) else {
            continue;
        };
        let _ = Command::new(env!("CARGO_BIN_EXE_phitex"))
            .arg("clean")
            .arg(file)
            .current_dir(at)
            .env("PHITEX_CACHE_DIR", cache)
            .output();
    }
    let _ = std::fs::remove_dir_all(d);
    std::fs::create_dir_all(d).expect("a scratch directory");
}
