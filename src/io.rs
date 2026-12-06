use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

const MAX_SCAN_DEPTH: usize = 6;
const MAX_SCAN_ENTRIES: usize = 1500;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct TreeEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
}

/// Normalizes a file's parent directory so bare relative paths like `"note.md"`
/// resolve to `"."` instead of an empty `Path::new("")`.
pub fn normalized_parent(path: &Path) -> PathBuf {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Validates a user-entered filename for the "New Markdown File" dialog, ensuring it is
/// a single normal filename (no path separators, drive/root prefixes, or `..` traversal).
pub fn validate_new_filename(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("File name cannot be empty.".to_string());
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains('\0') {
        return Err("File name cannot contain path separators.".to_string());
    }
    let mut name = trimmed.to_string();
    if !name.contains('.') {
        name.push_str(".md");
    }
    let p = Path::new(&name);
    let mut comps = p.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(name),
        _ => Err("Invalid file name.".to_string()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileSignature {
    pub mtime: SystemTime,
    pub len: u64,
    #[cfg(unix)]
    pub ino: u64,
}

fn file_signature_from_meta(meta: &fs::Metadata) -> Option<FileSignature> {
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    Some(FileSignature {
        mtime: meta.modified().ok()?,
        len: meta.len(),
        #[cfg(unix)]
        ino,
    })
}

pub fn file_signature(path: &Path) -> Option<FileSignature> {
    let meta = fs::metadata(path).ok()?;
    file_signature_from_meta(&meta)
}

/// Atomically writes UTF-8 content to `target` by writing to a sibling temp file
/// with `O_EXCL` and restrictive permissions, calling `sync_all()`, renaming into place,
/// and syncing the parent directory. Preserves symlinks by updating the canonical target.
pub fn atomic_write(target: &Path, content: &str) -> Result<Option<FileSignature>, String> {
    let resolved_target: PathBuf = match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf())
        }
        _ => target.to_path_buf(),
    };

    let parent = normalized_parent(&resolved_target);

    if !parent.exists() {
        fs::create_dir_all(&parent)
            .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
    }

    let existing_perms = fs::metadata(&resolved_target).ok().map(|m| m.permissions());

    let file_name = resolved_target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("document.md");
    let pid = std::process::id();

    let mut tmp_path = PathBuf::new();
    let mut file_opt: Option<File> = None;
    for _ in 0..16 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.vellum-tmp-{pid}-{seq}"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let mode = existing_perms
                .as_ref()
                .map(|p| p.mode() & 0o7777)
                .unwrap_or(0o600);
            opts.mode(mode);
        }
        match opts.open(&candidate) {
            Ok(f) => {
                tmp_path = candidate;
                file_opt = Some(f);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Failed creating temp file: {e}")),
        }
    }

    let mut f = file_opt.ok_or_else(|| "Failed to allocate unique temp file".to_string())?;

    let write_res = (|| -> std::io::Result<()> {
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        if let Some(perms) = existing_perms {
            f.set_permissions(perms)?;
        }
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed writing temp file: {e}"));
    }
    drop(f);

    if let Err(e) = fs::rename(&tmp_path, &resolved_target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "Failed atomic rename to {}: {e}",
            resolved_target.display()
        ));
    }

    // Best-effort parent directory fsync for crash durability.
    if let Ok(dir_handle) = File::open(&parent) {
        let _ = dir_handle.sync_all();
    }

    Ok(file_signature(&resolved_target))
}

pub fn read_markdown_file(path: &Path) -> Result<(String, Option<FileSignature>), String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("Not a regular file: {}", path.display()));
    }
    if meta.len() > 50 * 1024 * 1024 {
        return Err("File exceeds 50 MiB safety limit".to_string());
    }
    // Capture signature before reading so a concurrent write mid-read still triggers a follow-up reload.
    let sig = file_signature_from_meta(&meta);
    let text = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read UTF-8 file {}: {e}", path.display()))?;
    Ok((text, sig))
}

pub fn recovery_dir() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("vellum/recovery")
}

/// Stable 64-bit FNV-1a hash so recovery filenames remain deterministic across Rust releases.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn recovery_path_for(doc_path: Option<&Path>) -> PathBuf {
    let key = match doc_path {
        Some(p) => p.to_string_lossy().into_owned(),
        None => "untitled".to_string(),
    };
    let hash = fnv1a64(key.as_bytes());
    recovery_dir().join(format!("{hash:016x}.md"))
}

pub fn write_recovery_backup(doc_path: Option<&Path>, content: &str) -> Result<(), String> {
    let dir = recovery_dir();
    if !dir.exists() {
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed creating recovery dir {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
    }
    let path = recovery_path_for(doc_path);
    atomic_write(&path, content)?;
    Ok(())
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

        let dir = if target.is_dir() {
            target
        } else {
            normalized_parent(&target)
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

    fn unique_tmp(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("vellum-io-{label}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn atomic_write_roundtrip() {
        let tmp_dir = unique_tmp("roundtrip");
        let file = tmp_dir.join("note.md");
        atomic_write(&file, "# Test\n\nSafe atomic write!\n").unwrap();
        let (read_back, _) = read_markdown_file(&file).unwrap();
        assert_eq!(read_back, "# Test\n\nSafe atomic write!\n");
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_preserves_symlink_target() {
        use std::os::unix::fs::symlink;
        let tmp_dir = unique_tmp("symlink");
        fs::create_dir_all(&tmp_dir).unwrap();
        let real_file = tmp_dir.join("real.md");
        let link_file = tmp_dir.join("link.md");
        fs::write(&real_file, "before").unwrap();
        symlink(&real_file, &link_file).unwrap();

        atomic_write(&link_file, "after").unwrap();
        assert!(fs::symlink_metadata(&link_file).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&real_file).unwrap(), "after");

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn read_markdown_file_rejects_directories() {
        let tmp_dir = unique_tmp("dir");
        fs::create_dir_all(&tmp_dir).unwrap();
        assert!(read_markdown_file(&tmp_dir).is_err());
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn validate_new_filename_blocks_traversal_and_absolute_paths() {
        assert_eq!(validate_new_filename("notes").unwrap(), "notes.md");
        assert_eq!(validate_new_filename("notes.md").unwrap(), "notes.md");
        assert!(validate_new_filename("").is_err());
        assert!(validate_new_filename("   ").is_err());
        assert!(validate_new_filename("../escape.md").is_err());
        assert!(validate_new_filename("sub/dir.md").is_err());
        assert!(validate_new_filename("/etc/passwd").is_err());
        assert!(validate_new_filename("..").is_err());
        assert!(validate_new_filename(".").is_err());
    }

    #[test]
    fn recovery_dir_isolated_under_vellum() {
        let dir = recovery_dir();
        let s = dir.to_string_lossy();
        assert!(s.ends_with("vellum/recovery"), "got {s}");
    }

    #[test]
    fn normalized_parent_handles_bare_relative_paths() {
        assert_eq!(normalized_parent(Path::new("note.md")), PathBuf::from("."));
        assert_eq!(
            normalized_parent(Path::new("/tmp/note.md")),
            PathBuf::from("/tmp")
        );
    }

    #[test]
    fn file_signature_tracks_regular_files_and_changes() {
        let tmp_dir = unique_tmp("sig");
        fs::create_dir_all(&tmp_dir).unwrap();
        assert_eq!(file_signature(&tmp_dir), None);

        let file = tmp_dir.join("watch.md");
        assert_eq!(file_signature(&file), None);

        fs::write(&file, "hello").unwrap();
        let sig1 = file_signature(&file).expect("regular file should have a signature");
        assert_eq!(sig1.len, 5);

        fs::write(&file, "hello world!").unwrap();
        let sig2 = file_signature(&file).expect("updated file should have a signature");
        assert_eq!(sig2.len, 12);
        assert_ne!(sig1, sig2);

        fs::remove_file(&file).unwrap();
        assert_eq!(file_signature(&file), None);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn path_to_file_uri_encodes_special_chars() {
        assert_eq!(
            path_to_file_uri(Path::new("/home/nick/notes/my file #1's.md")),
            "file:///home/nick/notes/my%20file%20%231%27s.md"
        );
        assert_eq!(
            path_to_file_uri(Path::new(
                "/home/nick/repos/nm1o/notes/local-llm-stack-on-omarchy.md"
            )),
            "file:///home/nick/repos/nm1o/notes/local-llm-stack-on-omarchy.md"
        );
    }
}
