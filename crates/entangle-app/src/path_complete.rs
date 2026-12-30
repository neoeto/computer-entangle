//! Path address-bar Tab auto-completion and next-level subdirectory dropdown logic
//! shared by both Local and Remote panes in the File Transfer window.

use entangle_proto::FileEntry;

/// Maximum number of folder candidates rendered in a single address-bar dropdown.
pub const MAX_PATH_SUGGESTIONS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathBarSide {
    Local,
    Remote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathSplit {
    /// Directory path passed to `list_dir` / `FileControlRequest::ListDir`.
    pub query_dir: String,
    /// Partial directory name typed after the last separator (empty when listing children).
    pub prefix: String,
    /// Prefix ending with the path separator used to reconstruct completed paths in the input box.
    pub display_parent: String,
    /// Preferred path separator (`'/'` or `'\\'`).
    pub sep: char,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathSuggestion {
    /// Folder name shown in the dropdown row.
    pub name: String,
    /// Path used to navigate the file pane (without superfluous trailing separator except roots).
    pub nav_path: String,
    /// Path placed into the address bar (with trailing separator so the user can drill deeper).
    pub input_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabCompletionOutcome {
    NoMatch,
    /// Completed to a concrete directory (includes trailing separator to reveal next-level folders).
    CompletedDir {
        nav_path: String,
        input_path: String,
    },
    /// Extended the input to a longer common prefix shared by multiple matching folders.
    ExtendedPrefix {
        input_path: String,
    },
}

/// Per-pane address bar autocomplete & dropdown UI state.
#[derive(Debug, Default, Clone)]
pub struct PathDropdownState {
    pub open: bool,
    pub loading: bool,
    pub query_dir: String,
    pub display_parent: String,
    pub prefix: String,
    pub sep: char,
    pub suggestions: Vec<PathSuggestion>,
    pub highlighted: Option<usize>,
    /// `true` once the user explicitly pressed `ArrowUp`/`ArrowDown` in this dropdown session.
    pub keyboard_selected: bool,
    /// Last directory listing cached for instant prefix filtering without extra disk/network I/O.
    pub cached_dir: Option<(String, Vec<FileEntry>)>,
    /// Monotonic generation counter to discard stale async remote `ListDir` responses.
    pub request_seq: u64,
}

impl PathDropdownState {
    pub fn close(&mut self) {
        self.open = false;
        self.loading = false;
        self.highlighted = None;
        self.keyboard_selected = false;
    }

    pub fn move_highlight(&mut self, delta: isize) {
        if !self.open || self.suggestions.is_empty() {
            return;
        }
        let len = self.suggestions.len() as isize;
        let next = match (self.highlighted, self.keyboard_selected) {
            (Some(cur), true) => ((cur as isize + delta).rem_euclid(len)) as usize,
            _ if delta >= 0 => 0,
            _ => (len - 1) as usize,
        };
        self.highlighted = Some(next);
        self.keyboard_selected = true;
    }

    pub fn update_from_entries(&mut self, split: &PathSplit, entries: &[FileEntry]) {
        self.query_dir = split.query_dir.clone();
        self.display_parent = split.display_parent.clone();
        self.prefix = split.prefix.clone();
        self.sep = split.sep;
        self.loading = false;
        self.suggestions = filter_dir_suggestions(entries, split);
        self.highlighted = (!self.suggestions.is_empty()).then_some(0);
        self.keyboard_selected = false;
    }

    /// Return the currently highlighted suggestion when the user explicitly moved selection via arrows.
    pub fn keyboard_selected_suggestion(&self) -> Option<&PathSuggestion> {
        if !self.open || !self.keyboard_selected {
            return None;
        }
        self.highlighted.and_then(|i| self.suggestions.get(i))
    }
}

/// Split an address-bar input into `(query_dir, prefix, display_parent, sep)`.
///
/// When `browse_children_if_exact` is `true` and `input` does not end with a separator
/// (e.g. clicking the dropdown toggle button while `/Users/neo/Workspace` is displayed),
/// treats `input` itself as `query_dir` with an empty `prefix` so its next-level subdirectories
/// are listed immediately.
pub fn split_path_for_completion(
    input: &str,
    is_windows: bool,
    browse_children_if_exact: bool,
) -> Option<PathSplit> {
    let raw = input.trim().trim_matches('"').trim_matches('\'').trim();
    if raw.is_empty() {
        return None;
    }

    let looks_windows = is_windows
        || raw.contains('\\')
        || (raw.len() >= 2 && raw.as_bytes()[1] == b':' && raw.as_bytes()[0].is_ascii_alphabetic());
    let sep = if looks_windows { '\\' } else { '/' };

    if raw == "~" {
        return Some(PathSplit {
            query_dir: "~".to_string(),
            prefix: String::new(),
            display_parent: format!("~{sep}"),
            sep,
        });
    }

    if raw.ends_with('/') || raw.ends_with('\\') {
        let actual_sep = raw.chars().last().unwrap_or(sep);
        return Some(PathSplit {
            query_dir: normalize_dir_query(raw, actual_sep),
            prefix: String::new(),
            display_parent: raw.to_string(),
            sep: actual_sep,
        });
    }

    if browse_children_if_exact {
        let display_parent = append_trailing_sep(raw, sep);
        return Some(PathSplit {
            query_dir: normalize_dir_query(raw, sep),
            prefix: String::new(),
            display_parent,
            sep,
        });
    }

    if let Some(pos) = raw.rfind(['/', '\\']) {
        let before = &raw[..pos];
        let after = &raw[pos + 1..];
        let actual_sep = raw.as_bytes()[pos] as char;
        let display_parent = raw[..=pos].to_string();
        let query_dir = if before.is_empty() {
            actual_sep.to_string()
        } else if before.ends_with(':') {
            format!("{before}{actual_sep}")
        } else {
            before.to_string()
        };
        return Some(PathSplit {
            query_dir,
            prefix: after.to_string(),
            display_parent,
            sep: actual_sep,
        });
    }

    if raw.len() == 2 && raw.as_bytes()[1] == b':' && raw.as_bytes()[0].is_ascii_alphabetic() {
        let root = format!("{raw}\\");
        return Some(PathSplit {
            query_dir: root.clone(),
            prefix: String::new(),
            display_parent: root,
            sep: '\\',
        });
    }

    None
}

/// Filter directory entries into sorted folder suggestions matching `split.prefix`.
pub fn filter_dir_suggestions(entries: &[FileEntry], split: &PathSplit) -> Vec<PathSuggestion> {
    let show_hidden = split.prefix.starts_with('.');
    let prefix_lower = split.prefix.to_lowercase();

    let mut matched: Vec<(&FileEntry, bool)> = entries
        .iter()
        .filter(|e| e.is_dir)
        .filter(|e| show_hidden || !e.name.starts_with('.'))
        .filter_map(|e| {
            if prefix_lower.is_empty() {
                Some((e, true))
            } else if e.name.to_lowercase().starts_with(&prefix_lower) {
                let exact_case = e.name.starts_with(&split.prefix);
                Some((e, exact_case))
            } else {
                None
            }
        })
        .collect();

    matched.sort_by(|(a, a_exact), (b, b_exact)| {
        b_exact
            .cmp(a_exact)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });

    matched
        .into_iter()
        .take(MAX_PATH_SUGGESTIONS)
        .map(|(e, _)| {
            let nav_path = format!("{}{}", split.display_parent, e.name);
            let input_path = format!("{nav_path}{}", split.sep);
            PathSuggestion {
                name: e.name.clone(),
                nav_path,
                input_path,
            }
        })
        .collect()
}

/// Compute the outcome of pressing `Tab` given the current dropdown candidates and prefix.
pub fn compute_tab_completion(
    suggestions: &[PathSuggestion],
    display_parent: &str,
    prefix: &str,
    highlighted: Option<usize>,
    keyboard_selected: bool,
) -> TabCompletionOutcome {
    if suggestions.is_empty() {
        return TabCompletionOutcome::NoMatch;
    }

    if suggestions.len() == 1 {
        let only = &suggestions[0];
        return TabCompletionOutcome::CompletedDir {
            nav_path: only.nav_path.clone(),
            input_path: only.input_path.clone(),
        };
    }

    if keyboard_selected
        && let Some(idx) = highlighted
        && let Some(chosen) = suggestions.get(idx)
    {
        return TabCompletionOutcome::CompletedDir {
            nav_path: chosen.nav_path.clone(),
            input_path: chosen.input_path.clone(),
        };
    }

    let names: Vec<&str> = suggestions.iter().map(|s| s.name.as_str()).collect();
    let lcp = longest_common_prefix_ci(&names);
    if lcp.chars().count() > prefix.chars().count() {
        return TabCompletionOutcome::ExtendedPrefix {
            input_path: format!("{display_parent}{lcp}"),
        };
    }

    let target = highlighted
        .and_then(|i| suggestions.get(i))
        .unwrap_or(&suggestions[0]);
    TabCompletionOutcome::CompletedDir {
        nav_path: target.nav_path.clone(),
        input_path: target.input_path.clone(),
    }
}

/// Case-insensitive, Unicode-safe longest common prefix preserving the casing of `names[0]`.
pub fn longest_common_prefix_ci(names: &[&str]) -> String {
    let Some(first) = names.first() else {
        return String::new();
    };
    let mut prefix_chars: Vec<char> = first.chars().collect();
    for name in &names[1..] {
        let mut match_len = 0usize;
        for (a, b) in prefix_chars.iter().zip(name.chars()) {
            if a.to_lowercase().eq(b.to_lowercase()) {
                match_len += 1;
            } else {
                break;
            }
        }
        prefix_chars.truncate(match_len);
        if prefix_chars.is_empty() {
            break;
        }
    }
    prefix_chars.into_iter().collect()
}

pub fn append_trailing_sep(path: &str, sep: char) -> String {
    if path.ends_with('/') || path.ends_with('\\') {
        path.to_string()
    } else {
        format!("{path}{sep}")
    }
}

pub fn normalize_dir_query(raw: &str, sep: char) -> String {
    if raw == "/" || raw == "\\" {
        return raw.to_string();
    }
    if raw == "~/" || raw == "~\\" || raw == "~" {
        return "~".to_string();
    }
    let trimmed = raw.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return sep.to_string();
    }
    if trimmed.ends_with(':') {
        return format!("{trimmed}{sep}");
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_entry(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: format!("/tmp/{name}"),
            is_dir: true,
            size: 0,
            modified_unix_secs: 0,
            readonly: false,
        }
    }

    fn file_entry(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: format!("/tmp/{name}"),
            is_dir: false,
            size: 128,
            modified_unix_secs: 0,
            readonly: false,
        }
    }

    #[test]
    fn splits_unix_tilde_and_windows_paths_cleanly() {
        let s1 = split_path_for_completion("/Users/neo/", false, false).unwrap();
        assert_eq!(s1.query_dir, "/Users/neo");
        assert_eq!(s1.prefix, "");
        assert_eq!(s1.display_parent, "/Users/neo/");

        let s2 = split_path_for_completion("/Users/neo/Work", false, false).unwrap();
        assert_eq!(s2.query_dir, "/Users/neo");
        assert_eq!(s2.prefix, "Work");
        assert_eq!(s2.display_parent, "/Users/neo/");

        let s3 = split_path_for_completion("~/Doc", false, false).unwrap();
        assert_eq!(s3.query_dir, "~");
        assert_eq!(s3.prefix, "Doc");
        assert_eq!(s3.display_parent, "~/");

        let s4 = split_path_for_completion("C:\\Users\\neo\\Des", true, false).unwrap();
        assert_eq!(s4.query_dir, "C:\\Users\\neo");
        assert_eq!(s4.prefix, "Des");
        assert_eq!(s4.display_parent, "C:\\Users\\neo\\");

        let s5 = split_path_for_completion("C:\\", true, false).unwrap();
        assert_eq!(s5.query_dir, "C:\\");
        assert_eq!(s5.prefix, "");
        assert_eq!(s5.display_parent, "C:\\");

        let s6 = split_path_for_completion("/Users/neo/Workspace", false, true).unwrap();
        assert_eq!(s6.query_dir, "/Users/neo/Workspace");
        assert_eq!(s6.prefix, "");
        assert_eq!(s6.display_parent, "/Users/neo/Workspace/");
    }

    #[test]
    fn filters_directories_hides_dotfiles_and_handles_tab_completion() {
        let entries = vec![
            dir_entry(".git"),
            dir_entry("Documents"),
            dir_entry("Downloads"),
            dir_entry("Desktop"),
            file_entry("Document.pdf"),
            dir_entry("项目文档"),
            dir_entry("项目计划"),
        ];

        // Trailing slash hides dotfiles and files
        let split_all = split_path_for_completion("/Users/neo/", false, false).unwrap();
        let all = filter_dir_suggestions(&entries, &split_all);
        let all_names: Vec<&str> = all.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            all_names,
            vec!["Desktop", "Documents", "Downloads", "项目文档", "项目计划"]
        );

        // Dot prefix reveals hidden folders
        let split_dot = split_path_for_completion("/Users/neo/.", false, false).unwrap();
        let dot = filter_dir_suggestions(&entries, &split_dot);
        assert_eq!(dot.len(), 1);
        assert_eq!(dot[0].name, ".git");

        // Common prefix extension for "Do" -> "Do" (no longer), while "项目" -> stays "项目", "d" -> "D"
        let split_d = split_path_for_completion("/Users/neo/do", false, false).unwrap();
        let do_matches = filter_dir_suggestions(&entries, &split_d);
        assert_eq!(do_matches.len(), 2);
        // No longer common prefix beyond "Do": Tab completes top match with trailing slash
        assert_eq!(
            compute_tab_completion(&do_matches, &split_d.display_parent, &split_d.prefix, Some(0), false),
            TabCompletionOutcome::CompletedDir {
                nav_path: "/Users/neo/Documents".into(),
                input_path: "/Users/neo/Documents/".into(),
            }
        );

        // Common prefix extension on CJK names: "项" -> "项目"
        let split_cjk = split_path_for_completion("/Users/neo/项", false, false).unwrap();
        let cjk_matches = filter_dir_suggestions(&entries, &split_cjk);
        assert_eq!(
            compute_tab_completion(
                &cjk_matches,
                &split_cjk.display_parent,
                &split_cjk.prefix,
                Some(0),
                false,
            ),
            TabCompletionOutcome::ExtendedPrefix {
                input_path: "/Users/neo/项目".into(),
            }
        );

        // Explicit arrow selection completes selected item even if common prefix exists
        assert_eq!(
            compute_tab_completion(
                &cjk_matches,
                &split_cjk.display_parent,
                &split_cjk.prefix,
                Some(1),
                true,
            ),
            TabCompletionOutcome::CompletedDir {
                nav_path: "/Users/neo/项目计划".into(),
                input_path: "/Users/neo/项目计划/".into(),
            }
        );
    }
}
