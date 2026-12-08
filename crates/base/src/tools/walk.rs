//! Directory walking shared by the find and grep tools.

use std::path::Path;

/// Directories never descended into by find, grep, or ls recursion.
const IGNORED_DIRS: [&str; 9] = [
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "__pycache__",
    ".next",
    "out",
];

const MAX_DEPTH: usize = 32;

/// Calls `visit(absolute, relative)` for every regular file under `root`.
/// Unreadable directories and symlinks are skipped.
pub fn walk_files(root: &Path, visit: &mut dyn FnMut(&Path, &str)) {
    walk_dir(root, root, visit, 0);
}

fn walk_dir(root: &Path, dir: &Path, visit: &mut dyn FnMut(&Path, &str), depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(reader) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = reader.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if IGNORED_DIRS.contains(&name.as_str()) {
                continue;
            }
            walk_dir(root, &entry.path(), visit, depth + 1);
        } else if file_type.is_file() {
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            visit(&path, &relative);
        }
    }
}
