//! Build: work items. A work item is a Boards card, its workspace and its files on the branch
//! under `.pyro-studio/work/<card-key>/`: `brief.md`, `plan.json`.

pub mod brief;
pub mod chat;
pub mod compare;
pub mod items;
pub mod map;
pub mod plan;

use std::path::{Path, PathBuf};

/// `<worktree>/.pyro-studio/work/<card-key>`.
pub fn work_dir(worktree: &Path, card_key: &str) -> PathBuf {
    worktree.join(".pyro-studio").join("work").join(card_key.to_uppercase())
}

pub(crate) fn sha_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, path)
}
