//! Startup reclamation of dead agent runtime roots.
//!
//! A session runtime root under `agents/` and a brokered MCP root under
//! `brokered-mcp/` live exactly as long as the in-process session that owns
//! them. `close_session` removes both on the graceful path, so a build that is
//! only ever quit normally leaves nothing behind. A crash, a forced quit, or an
//! earlier naming scheme does: the root survives with the provider home inside
//! it, and a Codex home alone retains tens of megabytes of plugin cache.
//!
//! Reclamation is unconditional rather than matched against session bindings.
//! `DaemonState::open` holds the state-root lock before any gateway starts, so
//! no directory here can belong to a live session at startup, and a retained
//! root is dead state that the next `start_agent` would silently reuse.

use std::fs;
use std::path::Path;

/// Runtime directories whose lifetime is exactly one in-process session.
/// `workspace-transactions` is deliberately absent: it has its own recovery
/// contract in `recover_workspace_transactions`.
const RECLAIMED_RUNTIME_DIRECTORIES: [&str; 2] = ["agents", "brokered-mcp"];

/// Bound on entries inspected per directory, mirroring the isolated result
/// store. Reclamation must not become an unbounded startup cost.
const MAX_RECLAIMED_ENTRIES: usize = 1_025;

/// Bound on files visited while measuring a root. The measurement is
/// diagnostic only; removal is not bounded by it.
const MAX_MEASURED_FILES: usize = 16_384;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReclaimedRuntimeRoots {
    pub(super) roots: usize,
    pub(super) bytes: u64,
    pub(super) retained: usize,
}

pub(super) fn reclaim_orphaned_runtime_roots(state_directory: &Path) -> ReclaimedRuntimeRoots {
    let mut reclaimed = ReclaimedRuntimeRoots::default();
    for directory in RECLAIMED_RUNTIME_DIRECTORIES {
        reclaim_directory(&state_directory.join(directory), &mut reclaimed);
    }
    reclaimed
}

fn reclaim_directory(root: &Path, reclaimed: &mut ReclaimedRuntimeRoots) {
    let Ok(mut entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.by_ref().take(MAX_RECLAIMED_ENTRIES) {
        let Ok(entry) = entry else {
            reclaimed.retained += 1;
            continue;
        };
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            reclaimed.retained += 1;
            continue;
        };
        // A symlink is unlinked, never followed. Reclamation must not delete
        // whatever a stale or hostile link points at.
        if metadata.file_type().is_symlink() || metadata.is_file() {
            match fs::remove_file(&path) {
                Ok(()) => reclaimed.roots += 1,
                Err(_) => reclaimed.retained += 1,
            }
            continue;
        }
        let bytes = measure_directory(&path);
        match fs::remove_dir_all(&path) {
            Ok(()) => {
                reclaimed.roots += 1;
                reclaimed.bytes = reclaimed.bytes.saturating_add(bytes);
            }
            Err(_) => reclaimed.retained += 1,
        }
    }
    // Everything past the bound keeps using disk. Count it so the caller
    // reports a partial reclamation instead of reading it as a clean sweep.
    reclaimed.retained += entries.count();
}

fn measure_directory(root: &Path) -> u64 {
    let mut pending = vec![root.to_path_buf()];
    let mut bytes = 0u64;
    let mut visited = 0usize;
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries {
            if visited >= MAX_MEASURED_FILES {
                return bytes;
            }
            visited += 1;
            let Ok(entry) = entry else {
                continue;
            };
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            // Symlinks are counted as their own link size and never walked, so
            // measurement cannot loop or escape the root.
            if metadata.is_dir() {
                pending.push(path);
            } else {
                bytes = bytes.saturating_add(metadata.len());
            }
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn reclaim_removes_runtime_roots_left_by_a_crash() {
        let temporary = tempfile::tempdir().unwrap();
        let state = temporary.path();
        write_file(
            &state.join("agents/session-2/codex-home/plugins/cache.json"),
            &[7; 512],
        );
        write_file(&state.join("agents/session-3-abc/home/state.db"), &[7; 256]);
        write_file(&state.join("brokered-mcp/task-1/socket.json"), &[7; 128]);

        let reclaimed = reclaim_orphaned_runtime_roots(state);

        assert_eq!(reclaimed.roots, 3);
        assert_eq!(reclaimed.bytes, 896);
        assert_eq!(reclaimed.retained, 0);
        assert_eq!(
            std::fs::read_dir(state.join("agents")).unwrap().count(),
            0,
            "agent runtime roots survived reclamation"
        );
        assert_eq!(
            std::fs::read_dir(state.join("brokered-mcp")).unwrap().count(),
            0,
            "brokered MCP roots survived reclamation"
        );
    }

    #[test]
    fn reclaim_unlinks_a_symlink_without_following_it() {
        let temporary = tempfile::tempdir().unwrap();
        let state = temporary.path().join("state");
        let outside = temporary.path().join("outside");
        write_file(&outside.join("keep.json"), &[7; 64]);
        std::fs::create_dir_all(state.join("agents")).unwrap();
        std::os::unix::fs::symlink(&outside, state.join("agents/session-9")).unwrap();

        let reclaimed = reclaim_orphaned_runtime_roots(&state);

        assert_eq!(reclaimed.roots, 1);
        assert_eq!(reclaimed.bytes, 0);
        assert!(
            outside.join("keep.json").is_file(),
            "reclamation followed a symlink out of the state root"
        );
    }

    #[test]
    fn reclaim_leaves_directories_it_does_not_own() {
        let temporary = tempfile::tempdir().unwrap();
        let state = temporary.path();
        write_file(&state.join("workspace-transactions/tx-1/plan.json"), &[7; 32]);
        write_file(&state.join("editor-lsp/session-1/cache.bin"), &[7; 32]);
        write_file(&state.join("agent-session-bindings.json"), &[7; 32]);

        let reclaimed = reclaim_orphaned_runtime_roots(state);

        assert_eq!(reclaimed, ReclaimedRuntimeRoots::default());
        assert!(state.join("workspace-transactions/tx-1/plan.json").is_file());
        assert!(state.join("editor-lsp/session-1/cache.bin").is_file());
        assert!(state.join("agent-session-bindings.json").is_file());
    }

    #[test]
    fn reclaim_is_a_noop_on_a_fresh_state_directory() {
        let temporary = tempfile::tempdir().unwrap();

        let reclaimed = reclaim_orphaned_runtime_roots(temporary.path());

        assert_eq!(reclaimed, ReclaimedRuntimeRoots::default());
    }
}
