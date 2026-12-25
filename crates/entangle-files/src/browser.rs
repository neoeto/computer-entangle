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
            let p = PathBuf::from(&path);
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
    }
}

/// Default initial directory for the local file browser.
pub fn default_home_dir() -> PathBuf {
    UserDirs::new()
        .map(|u| u.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}
