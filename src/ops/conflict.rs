use std::path::{Path, PathBuf};

/// Action to take when a destination already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictAction {
    Replace,
    Skip,
    Rename,
}

/// A single conflict decision. When `apply_to_all` is set, the
/// [`ConflictPolicy`] remembers `action` as its sticky action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConflictDecision {
    pub action: ConflictAction,
    pub apply_to_all: bool,
}

impl ConflictDecision {
    pub fn new(action: ConflictAction, apply_to_all: bool) -> Self {
        Self {
            action,
            apply_to_all,
        }
    }
}

/// Conflict policy holding a sticky action learned from a decision
/// made with `apply_to_all`.
#[derive(Debug, Clone, Default)]
pub struct ConflictPolicy {
    sticky: Option<ConflictAction>,
}

impl ConflictPolicy {
    pub fn new() -> Self {
        Self { sticky: None }
    }

    pub fn sticky_action(&self) -> Option<ConflictAction> {
        self.sticky
    }

    /// Record a decision. Returns the effective action.
    pub fn record(&mut self, decision: ConflictDecision) -> ConflictAction {
        if decision.apply_to_all {
            self.sticky = Some(decision.action);
        }
        decision.action
    }

    /// Resolve without a silent default: fresh decision wins, else sticky,
    /// else `None` so the caller can report `AlreadyExists`.
    pub fn resolve_opt(&mut self, decision: Option<ConflictDecision>) -> Option<ConflictAction> {
        if let Some(decision) = decision {
            return Some(self.record(decision));
        }
        self.sticky
    }

    /// Resolve a conflict. A fresh `decision` wins and is recorded;
    /// otherwise the sticky action is used; otherwise `default`.
    pub fn resolve(
        &mut self,
        decision: Option<ConflictDecision>,
        default: ConflictAction,
    ) -> ConflictAction {
        if let Some(decision) = decision {
            return self.record(decision);
        }
        self.sticky.unwrap_or(default)
    }
}

/// Return a non-colliding copy path next to `target`:
/// `name (copy).ext`, then `name (copy 2).ext`, and so on.
pub fn unique_copy_path(target: &Path) -> PathBuf {
    let Some(file_name) = target.file_name() else {
        return target.to_path_buf();
    };
    let parent = target.parent();
    let join_name = |name: std::ffi::OsString| -> PathBuf {
        match parent {
            Some(p) => p.join(name),
            None => PathBuf::from(name),
        }
    };
    if let Some(file_name_str) = file_name.to_str() {
        let (stem, ext) = split_stem_ext(file_name_str);
        let candidate = |suffix: &str| -> PathBuf {
            let name = if ext.is_empty() {
                format!("{stem} {suffix}")
            } else {
                format!("{stem} {suffix}.{ext}")
            };
            join_name(name.into())
        };
        let first = candidate("(copy)");
        if fs_is_absent(&first) {
            return first;
        }
        let mut n = 2_u32;
        loop {
            let path = candidate(&format!("(copy {n})"));
            if fs_is_absent(&path) {
                return path;
            }
            n += 1;
        }
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
            let bytes = file_name.as_bytes();
            let mut n = 1_u32;
            loop {
                let suffix = if n == 1 {
                    " (copy)".to_owned()
                } else {
                    format!(" (copy {n})")
                };
                let mut new_bytes = bytes.to_vec();
                new_bytes.extend_from_slice(suffix.as_bytes());
                let path = join_name(std::ffi::OsString::from_vec(new_bytes));
                if fs_is_absent(&path) {
                    return path;
                }
                n += 1;
            }
        }
        #[cfg(not(unix))]
        {
            let mut n = 1_u32;
            loop {
                let suffix = if n == 1 {
                    " (copy)"
                } else {
                    format!(" (copy {n})")
                };
                let path = join_name(format!("{}{suffix}", file_name.to_string_lossy()).into());
                if fs_is_absent(&path) {
                    return path;
                }
                n += 1;
            }
        }
    }
}

fn fs_is_absent(path: &Path) -> bool {
    // symlink_metadata (not Path::exists) so dangling symlinks count as taken.
    std::fs::symlink_metadata(path).is_err()
}

fn split_stem_ext(file_name: &str) -> (&str, &str) {
    // Dotfiles like ".gitignore" have no extension.
    if file_name.starts_with('.') && file_name[1..].find('.').is_none() {
        return (file_name, "");
    }
    match file_name.rfind('.') {
        Some(0) | None => (file_name, ""),
        Some(idx) => (&file_name[..idx], &file_name[idx + 1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> crate::Result<PathBuf> {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("rfiles-conflict-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| crate::Error::io_path(&dir, e))?;
        Ok(dir)
    }

    #[test]
    fn unique_copy_path_first_candidate() {
        match temp_dir() {
            Ok(dir) => {
                let target = dir.join("report.pdf");
                let got = unique_copy_path(&target);
                assert_eq!(got, dir.join("report (copy).pdf"));
                let _ = std::fs::remove_dir_all(&dir);
            }
            Err(_err) => (),
        }
    }

    #[test]
    fn unique_copy_path_increments() {
        match temp_dir() {
            Ok(dir) => {
                let target = dir.join("a.txt");
                let _ = std::fs::write(&target, b"x");
                // Create first copy so numbering moves to 2.
                let first = dir.join("a (copy).txt");
                let _ = std::fs::write(&first, b"x");
                assert_eq!(unique_copy_path(&target), dir.join("a (copy 2).txt"));
                let _ = std::fs::remove_dir_all(&dir);
            }
            Err(_err) => (),
        }
    }

    #[test]
    fn unique_copy_path_dotfile_and_no_ext() {
        let dir = Path::new("/nonexistent-dir-for-test");
        assert_eq!(
            unique_copy_path(&dir.join(".gitignore")),
            dir.join(".gitignore (copy)")
        );
        assert_eq!(
            unique_copy_path(&dir.join("README")),
            dir.join("README (copy)")
        );
    }

    #[test]
    fn unique_copy_path_dangling_symlink_counts_as_taken() {
        match temp_dir() {
            Ok(dir) => {
                let target = dir.join("a.txt");
                let _ = std::fs::write(&target, b"x");
                let dangling = dir.join("a (copy).txt");
                #[cfg(unix)]
                {
                    let _ = std::os::unix::fs::symlink(dir.join("missing"), &dangling);
                }
                assert_eq!(unique_copy_path(&target), dir.join("a (copy 2).txt"));
                let _ = std::fs::remove_dir_all(&dir);
            }
            Err(_err) => (),
        }
    }

    #[test]
    fn policy_sticky_only_on_apply_to_all() {
        let mut policy = ConflictPolicy::new();
        assert_eq!(policy.sticky_action(), None);
        let action = policy.record(ConflictDecision::new(ConflictAction::Skip, false));
        assert_eq!(action, ConflictAction::Skip);
        assert_eq!(policy.sticky_action(), None);
        policy.record(ConflictDecision::new(ConflictAction::Rename, true));
        assert_eq!(policy.sticky_action(), Some(ConflictAction::Rename));
        assert_eq!(
            policy.resolve(None, ConflictAction::Replace),
            ConflictAction::Rename
        );
    }
}
