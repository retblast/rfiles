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
    let Some(file_name) = target.file_name().and_then(std::ffi::OsStr::to_str) else {
        return target.to_path_buf();
    };
    let (stem, ext) = split_stem_ext(file_name);
    let parent = target.parent();
    let candidate = |suffix: &str| -> PathBuf {
        let name = if ext.is_empty() {
            format!("{stem} {suffix}")
        } else {
            format!("{stem} {suffix}.{ext}")
        };
        match parent {
            Some(p) => p.join(name),
            None => PathBuf::from(name),
        }
    };
    let first = candidate("(copy)");
    if !first.exists() {
        return first;
    }
    let mut n = 2_u32;
    loop {
        let path = candidate(&format!("(copy {n})"));
        if !path.exists() {
            return path;
        }
        n += 1;
    }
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
            Err(err) => panic!("temp dir failed: {err}"),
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
            Err(err) => panic!("temp dir failed: {err}"),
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
