//! Workspace JS/TS/JSX corpus discovery and deterministic sampling.

use std::fs;
use std::path::{Path, PathBuf};

use cow_utils::CowUtils as _;
use oxc_span::SourceType;
use oxc_tasks_common::normalize_path;
use rand::RngExt as _;
use rand::rngs::StdRng;
use walkdir::{DirEntry, WalkDir};

use crate::known_issues::is_known_pathological_fixture;

/// A single workspace corpus file prepared for sweeping across profiles.
#[derive(Debug, Clone)]
pub struct CorpusFile {
    pub rel_path: String,
    pub source_type: SourceType,
    pub source: String,
}

/// Directories skipped during workspace corpus discovery.
const SKIP_DIRS: [&str; 9] = [
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    "snapshots",
    "test262",
    "babel",
    "typescript",
];

fn should_descend(entry: &DirEntry) -> bool {
    if !entry.file_type().is_dir() {
        return true;
    }
    let name = entry.file_name().to_string_lossy();
    !SKIP_DIRS.contains(&name.as_ref())
}

fn is_js_ts_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    if !matches!(ext, "js" | "jsx" | "ts" | "tsx" | "mjs" | "mts" | "cjs" | "cts") {
        return false;
    }
    // Skip `.d.ts` ambient declaration files (no executable JS functions).
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    !file_name.ends_with(".d.ts")
        && !file_name.ends_with(".d.mts")
        && !file_name.ends_with(".d.cts")
}

/// Infer [`SourceType`] for a workspace file.
///
/// Files inside `crates/oxc_react_compiler/fixtures/` are parsed as TSX modules
/// (or TSX scripts when first line has `@script`), matching `tests/common/mod.rs`.
pub fn infer_source_type(path: &Path, source: &str) -> SourceType {
    let normalized = normalize_path(path);
    if normalized.contains("oxc_react_compiler/fixtures/") {
        let is_script = source.lines().next().unwrap_or("").contains("@script");
        return if is_script {
            SourceType::tsx().with_script(true)
        } else {
            SourceType::tsx().with_module(true)
        };
    }
    SourceType::from_path(path).unwrap_or_else(|_| SourceType::tsx())
}

/// Discover JS/TS/JSX files under `root_dir`, sorted deterministically.
///
/// When `max_count` is `Some(n)` and fewer than all discovered files are requested,
/// deterministically samples `n` files using `rng` (or takes the first `n` when `rng` is `None`).
pub fn discover_corpus(
    root_dir: &Path,
    workspace_root: &Path,
    allow_known_hangs: bool,
    max_count: Option<usize>,
    rng: Option<&mut StdRng>,
) -> Vec<CorpusFile> {
    let mut paths: Vec<PathBuf> = WalkDir::new(root_dir)
        .into_iter()
        .filter_entry(should_descend)
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(DirEntry::into_path)
        .filter(|p| is_js_ts_file(p))
        .collect();
    // Sort by slash-normalized paths so sampling is identical across Linux, macOS, and Windows.
    paths.sort_by_cached_key(|p| normalize_path(p));

    if !allow_known_hangs {
        paths.retain(|p| {
            let norm = normalize_path(p);
            !is_known_pathological_fixture(&norm)
        });
    }

    if let Some(limit) = max_count
        && paths.len() > limit
    {
        if let Some(r) = rng {
            // Deterministic partial Fisher-Yates shuffle to sample `limit` files.
            for i in 0..limit {
                let j = r.random_range(i..paths.len());
                paths.swap(i, j);
            }
            paths.truncate(limit);
            paths.sort_by_cached_key(|p| normalize_path(p));
        } else {
            paths.truncate(limit);
        }
    }

    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        // Skip very large generated bundles (>512 KiB) in corpus sweeps to keep latency bounded.
        if raw.len() > 512 * 1024 {
            continue;
        }
        let source = raw.cow_replace("\r\n", "\n").into_owned();
        let source_type = infer_source_type(&path, &source);
        let rel_path = normalize_path(path.strip_prefix(workspace_root).unwrap_or(&path));
        files.push(CorpusFile { rel_path, source_type, source });
    }
    files
}
