use std::collections::hash_map::DefaultHasher;
use std::fs::{self, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MAX_SCAN_DEPTH: usize = 6;
const MAX_SCAN_ENTRIES: usize = 1500;

#[derive(Debug, Clone)]
pub struct TreeEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
}

/// Atomically writes UTF-8 content to `target` by writing to a sibling temp file,
/// calling `sync_all()`, and renaming into place so crashes never corrupt user files.
pub fn atomic_write(target: &Path, content: &str) -> Result<Option<SystemTime>, String> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    if !parent.exists() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
    }

    let existing_perms = fs::metadata(target).ok().map(|m| m.permissions());

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("document.md");
    let pid = std::process::id();
    let tmp_path = parent.join(format!(".{file_name}.vellum-tmp-{pid}"));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        if let Some(perms) = existing_perms {
            let _ = f.set_permissions(perms);
        }
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed writing temp file: {e}"));
    }

    if let Err(e) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed atomic rename to {}: {e}", target.display()));
    }

    Ok(file_mtime(target))
}

pub fn read_markdown_file(path: &Path) -> Result<(String, Option<SystemTime>), String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    if meta.len() > 50 * 1024 * 1024 {
        return Err("File exceeds 50 MiB safety limit".to_string());
    }
    let text = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read UTF-8 file {}: {e}", path.display()))?;
    let mtime = meta.modified().ok();
    Ok((text, mtime))
}

pub fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

pub fn recovery_dir() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("vellum/recovery")
}

fn recovery_path_for(doc_path: Option<&Path>) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    match doc_path {
        Some(p) => p.to_string_lossy().hash(&mut hasher),
        None => "untitled".hash(&mut hasher),
    }
    let hash = hasher.finish();
    recovery_dir().join(format!("{hash:016x}.md"))
}

pub fn write_recovery_backup(doc_path: Option<&Path>, content: &str) {
    let path = recovery_path_for(doc_path);
    let _ = atomic_write(&path, content);
}

pub fn clear_recovery_backup(doc_path: Option<&Path>) {
    let path = recovery_path_for(doc_path);
    let _ = fs::remove_file(path);
}

/// Scans a workspace folder for Markdown/text files safely with depth and entry caps.
pub fn scan_workspace_tree(root: &Path) -> Vec<TreeEntry> {
    let mut entries = Vec::new();
    scan_dir_recursive(root, 0, &mut entries);
    entries
}

fn scan_dir_recursive(dir: &Path, depth: usize, out: &mut Vec<TreeEntry>) {
    if depth > MAX_SCAN_DEPTH || out.len() >= MAX_SCAN_ENTRIES {
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };

    let mut dirs_found: Vec<(String, PathBuf)> = Vec::new();
    let mut files_found: Vec<(String, PathBuf)> = Vec::new();

    for entry in read_dir.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || matches!(name.as_str(), "target" | "node_modules" | "build") {
            continue;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            dirs_found.push((name, path));
        } else if ft.is_file() && is_markdown_file(&path) {
            files_found.push((name, path));
        }
    }

    dirs_found.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    files_found.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));

    for (name, path) in dirs_found {
        if out.len() >= MAX_SCAN_ENTRIES {
            break;
        }
        let idx = out.len();
        out.push(TreeEntry {
            path: path.clone(),
            name,
            is_dir: true,
            depth,
        });
        let before_children = out.len();
        scan_dir_recursive(&path, depth + 1, out);
        // Prune empty directories (directories with no Markdown files inside)
        if out.len() == before_children {
            out.truncate(idx);
        }
    }

    for (name, path) in files_found {
        if out.len() >= MAX_SCAN_ENTRIES {
            break;
        }
        out.push(TreeEntry {
            path,
            name,
            is_dir: false,
            depth,
        });
    }
}

pub fn is_markdown_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "md" | "markdown" | "mdown" | "mkd" | "mdx" | "txt"
    )
}

/// Encodes an absolute filesystem path into an RFC 8089 `file://` URI, percent-encoding
/// non-URI-safe bytes (including spaces, `#`, `?`, `'`, `%`, and non-ASCII UTF-8).
pub fn path_to_file_uri(path: &Path) -> String {
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes()
    };
    #[cfg(not(unix))]
    let bytes = path.to_string_lossy().into_owned().into_bytes();

    let mut out = String::from("file://");
    for &b in bytes.iter() {
        let is_unreserved = b.is_ascii_alphanumeric()
            || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':');
        if is_unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Opens the user's default file manager at the directory containing `path`, selecting
/// the file via `org.freedesktop.FileManager1.ShowItems` when available and falling back
/// to opening the parent directory with `xdg-open`. Runs asynchronously on a detached thread.
pub fn reveal_in_file_manager(path: &Path) {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    std::thread::spawn(move || {
        use std::process::{Command, Stdio};

        if target.exists() {
            let uri = path_to_file_uri(&target);

            // 1. Prefer busctl (passes URI as a raw argv item, zero string-quoting issues)
            let busctl_ok = Command::new("busctl")
                .args([
                    "--user",
                    "call",
                    "org.freedesktop.FileManager1",
                    "/org/freedesktop/FileManager1",
                    "org.freedesktop.FileManager1",
                    "ShowItems",
                    "ass",
                    "1",
                    &uri,
                    "",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if busctl_ok {
                return;
            }

            // 2. Fallback to gdbus (safe because `'` and `\` are percent-encoded in `uri`)
            let gdbus_arg = format!("['{uri}']");
            let gdbus_ok = Command::new("gdbus")
                .args([
                    "call",
                    "--session",
                    "--dest",
                    "org.freedesktop.FileManager1",
                    "--object-path",
                    "/org/freedesktop/FileManager1",
                    "--method",
                    "org.freedesktop.FileManager1.ShowItems",
                    &gdbus_arg,
                    "",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if gdbus_ok {
                return;
            }
        }

        // 3. Universal fallback: open the parent directory in the default file manager
        let dir = if target.is_dir() {
            target
        } else {
            target
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        };
        let _ = Command::new("xdg-open")
            .arg(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn atomic_write_roundtrip() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_dir = std::env::temp_dir().join(format!("vellum-test-{nanos}"));
        let file = tmp_dir.join("note.md");
        atomic_write(&file, "# Test\n\nSafe atomic write!\n").unwrap();
        let (read_back, _) = read_markdown_file(&file).unwrap();
        assert_eq!(read_back, "# Test\n\nSafe atomic write!\n");
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn path_to_file_uri_encodes_special_chars() {
        assert_eq!(
            path_to_file_uri(Path::new("/home/nick/notes/my file #1's.md")),
            "file:///home/nick/notes/my%20file%20%231%27s.md"
        );
        assert_eq!(
            path_to_file_uri(Path::new("/home/nick/repos/nm1o/notes/local-llm-stack-on-omarchy.md")),
            "file:///home/nick/repos/nm1o/notes/local-llm-stack-on-omarchy.md"
        );
    }
}
