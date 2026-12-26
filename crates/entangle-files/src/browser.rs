use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use directories::UserDirs;
use entangle_proto::{FileControlRequest, FileControlResponse, FileEntry};

/// List top-level filesystem roots (Home + Volumes on macOS/Linux; Drive letters + Home on Windows).
pub fn list_roots() -> Vec<FileEntry> {
    let mut roots = Vec::new();
    if let Some(user_dirs) = UserDirs::new() {
        let home = user_dirs.home_dir();
        if let Ok(entry) = entry_from_path(home, Some("Home".into())) {
            roots.push(entry);
        }
        if let Some(desktop) = user_dirs.desktop_dir()
            && let Ok(entry) = entry_from_path(desktop, Some("Desktop".into()))
        {
            roots.push(entry);
        }
        if let Some(downloads) = user_dirs.download_dir()
            && let Ok(entry) = entry_from_path(downloads, Some("Downloads".into()))
        {
            roots.push(entry);
        }
    }

    #[cfg(target_os = "windows")]
    {
        for letter in b'A'..=b'Z' {
            let root = format!("{}:\\", letter as char);
            let p = Path::new(&root);
            if p.exists() {
                roots.push(FileEntry {
                    name: root.clone(),
                    path: root,
                    is_dir: true,
                    size: 0,
                    modified_unix_secs: 0,
                    readonly: false,
                });
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(entry) = entry_from_path(Path::new("/"), Some("/".into())) {
            roots.push(entry);
        }
        let volumes = Path::new("/Volumes");
        if volumes.is_dir()
            && let Ok(rd) = fs::read_dir(volumes)
        {
            for item in rd.flatten() {
                if let Ok(entry) = entry_from_path(&item.path(), None) {
                    roots.push(entry);
                }
            }
        }
    }

    roots
}

/// List immediate children of a directory, sorted with directories first then alphabetically.
pub fn list_dir(path: &Path) -> Result<Vec<FileEntry>, std::io::Error> {
    let mut entries = Vec::new();
    for item in fs::read_dir(path)? {
        let Ok(dir_entry) = item else { continue };
        if let Ok(fe) = entry_from_path(&dir_entry.path(), None) {
            entries.push(fe);
        }
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

pub fn entry_from_path(
    path: &Path,
    override_name: Option<String>,
) -> Result<FileEntry, std::io::Error> {
    let meta = fs::metadata(path)?;
    let name = override_name.unwrap_or_else(|| {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned())
    });
    let modified_unix_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    Ok(FileEntry {
        name,
        path: path.to_string_lossy().into_owned(),
        is_dir: meta.is_dir(),
        size: if meta.is_dir() { 0 } else { meta.len() },
        modified_unix_secs,
        readonly: meta.permissions().readonly(),
    })
}

/// Handle a `FileControlRequest` locally on the Host side.
pub fn handle_file_control_request(req: FileControlRequest) -> FileControlResponse {
    match req {
        FileControlRequest::ListRoots => FileControlResponse::Roots(list_roots()),
        FileControlRequest::ListDir { path } => {
            let trimmed = path.trim();
            let p = if trimmed == "~" {
                default_home_dir()
            } else if let Some(rest) = trimmed
                .strip_prefix("~/")
                .or_else(|| trimmed.strip_prefix("~\\"))
            {
                default_home_dir().join(rest)
            } else {
                PathBuf::from(trimmed)
            };
            match list_dir(&p) {
                Ok(entries) => FileControlResponse::DirEntries {
                    path: p.to_string_lossy().into_owned(),
                    entries,
                },
                Err(e) => FileControlResponse::Error(e.to_string()),
            }
        }
        FileControlRequest::Stat { path } => match entry_from_path(Path::new(&path), None) {
            Ok(entry) => FileControlResponse::Stat(entry),
            Err(e) => FileControlResponse::Error(e.to_string()),
        },
        FileControlRequest::CreateDir { path } => match fs::create_dir_all(&path) {
            Ok(()) => FileControlResponse::Ok,
            Err(e) => FileControlResponse::Error(e.to_string()),
        },
        FileControlRequest::Delete { path, recursive } => {
            let p = Path::new(&path);
            let res = if p.is_dir() {
                if recursive {
                    fs::remove_dir_all(p)
                } else {
                    fs::remove_dir(p)
                }
            } else {
                fs::remove_file(p)
            };
            match res {
                Ok(()) => FileControlResponse::Ok,
                Err(e) => FileControlResponse::Error(e.to_string()),
            }
        }
        FileControlRequest::Rename { from, to } => {
            if from.trim().is_empty() || to.trim().is_empty() {
                return FileControlResponse::Error("源路径或目标路径不能为空".into());
            }
            if from == to {
                return FileControlResponse::Ok;
            }
            let src = Path::new(&from);
            let dst = Path::new(&to);
            if !src.exists() {
                return FileControlResponse::Error(format!("源路径不存在: {from}"));
            }
            if dst.exists() {
                return FileControlResponse::Error(format!("目标已存在: {to}"));
            }
            match fs::rename(src, dst) {
                Ok(()) => FileControlResponse::Ok,
                Err(e) => FileControlResponse::Error(e.to_string()),
            }
        }
    }
}

/// A single file discovered during recursive local directory traversal:
/// `(absolute_local_path, relative_posix_path, file_size)`.
pub type LocalWalkEntry = (PathBuf, String, u64);

/// Result of recursively walking a local path: `(relative_dirs, files)`.
pub type LocalWalkResult = (Vec<String>, Vec<LocalWalkEntry>);

/// Recursively walk a local directory (or single file) and return:
/// - `dirs`: relative subdirectory paths (POSIX `/` separated, including empty directories)
/// - `files`: `(absolute_local_path, relative_posix_path, file_size)` tuples
pub fn collect_local_files_recursive(root: &Path) -> Result<LocalWalkResult, std::io::Error> {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    if root.is_file() {
        let size = fs::metadata(root)?.len();
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file.bin".into());
        files.push((root.to_path_buf(), name, size));
        return Ok((dirs, files));
    }

    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((cur_abs, cur_rel)) = stack.pop() {
        let mut children: Vec<_> = fs::read_dir(&cur_abs)?
            .filter_map(|e| e.ok())
            .collect();
        children.sort_by_key(|e| e.file_name());

        for entry in children {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            // Skip symlinks to prevent directory traversal loops
            if meta.file_type().is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if cur_rel.is_empty() {
                name
            } else {
                format!("{cur_rel}/{name}")
            };
            if meta.is_dir() {
                dirs.push(rel.clone());
                stack.push((path, rel));
            } else if meta.is_file() {
                files.push((path, rel, meta.len()));
            }
        }
    }
    Ok((dirs, files))
}

/// Default initial directory for the local file browser.
pub fn default_home_dir() -> PathBuf {
    UserDirs::new()
        .map(|u| u.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_create_rename_delete_and_recursive_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("alpha").join("nested");
        assert_eq!(
            handle_file_control_request(FileControlRequest::CreateDir {
                path: sub.to_string_lossy().into_owned(),
            }),
            FileControlResponse::Ok
        );
        assert!(sub.is_dir());

        let file_a = sub.join("hello.txt");
        fs::write(&file_a, b"world").unwrap();
        let empty_dir = tmp.path().join("alpha").join("empty");
        fs::create_dir(&empty_dir).unwrap();

        let (dirs, files) = collect_local_files_recursive(&tmp.path().join("alpha")).unwrap();
        assert!(dirs.contains(&"nested".to_string()));
        assert!(dirs.contains(&"empty".to_string()));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].1, "nested/hello.txt");
        assert_eq!(files[0].2, 5);

        let renamed = sub.join("renamed.txt");
        assert_eq!(
            handle_file_control_request(FileControlRequest::Rename {
                from: file_a.to_string_lossy().into_owned(),
                to: renamed.to_string_lossy().into_owned(),
            }),
            FileControlResponse::Ok
        );
        assert!(renamed.is_file());
        assert!(!file_a.exists());

        assert_eq!(
            handle_file_control_request(FileControlRequest::Delete {
                path: tmp.path().join("alpha").to_string_lossy().into_owned(),
                recursive: true,
            }),
            FileControlResponse::Ok
        );
        assert!(!tmp.path().join("alpha").exists());
    }
}
