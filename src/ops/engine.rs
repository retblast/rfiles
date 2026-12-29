use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_channel::{Receiver, Sender, unbounded};

use super::conflict::{ConflictAction, ConflictPolicy, unique_copy_path};
use super::trash;
use crate::{Error, Result};

/// Kind of file operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Copy,
    Move,
    Delete,
    Trash,
    Mkdir,
    Rename,
    Duplicate,
}

/// Progress snapshot emitted while an operation runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpProgress {
    pub kind: OpKind,
    pub completed_items: u64,
    pub total_items: u64,
    pub current_path: Option<PathBuf>,
    pub bytes_copied: u64,
    pub total_bytes: u64,
    pub done: bool,
    pub cancelled: bool,
    pub error: Option<String>,
}

impl OpProgress {
    pub fn new(kind: OpKind) -> Self {
        Self {
            kind,
            completed_items: 0,
            total_items: 0,
            current_path: None,
            bytes_copied: 0,
            total_bytes: 0,
            done: false,
            cancelled: false,
            error: None,
        }
    }

    fn finished(mut self) -> Self {
        self.done = true;
        self
    }

    fn with_error(mut self, err: &Error) -> Self {
        self.done = true;
        self.cancelled = matches!(err, Error::Cancelled);
        self.error = Some(err.to_string());
        self
    }
}

/// Handle to a running operation: set `cancel` to stop it, drain
/// `progress` for updates.
#[derive(Debug)]
pub struct OpHandle {
    pub cancel: Arc<AtomicBool>,
    pub progress: Receiver<OpProgress>,
}

/// A job accepted by [`spawn_op`].
#[derive(Debug, Clone)]
pub enum OpJob {
    Copy { src: PathBuf, dst: PathBuf },
    Move { src: PathBuf, dst: PathBuf },
    Rename { src: PathBuf, dst: PathBuf },
    Mkdir { path: PathBuf },
    Duplicate { src: PathBuf },
    Delete { path: PathBuf },
    Trash { path: PathBuf },
}

impl OpJob {
    fn kind(&self) -> OpKind {
        match self {
            Self::Copy { .. } => OpKind::Copy,
            Self::Move { .. } => OpKind::Move,
            Self::Rename { .. } => OpKind::Rename,
            Self::Mkdir { .. } => OpKind::Mkdir,
            Self::Duplicate { .. } => OpKind::Duplicate,
            Self::Delete { .. } => OpKind::Delete,
            Self::Trash { .. } => OpKind::Trash,
        }
    }

    fn run(
        &self,
        cancel: &AtomicBool,
        progress: &Sender<OpProgress>,
        policy: &mut ConflictPolicy,
    ) -> Result<()> {
        match self {
            Self::Copy { src, dst } => copy_dir_or_file(src, dst, cancel, progress, policy),
            Self::Move { src, dst } => move_dir_or_file(src, dst, cancel, progress, policy),
            Self::Rename { src, dst } => rename_entry(src, dst, cancel, progress, policy),
            Self::Mkdir { path } => create_dir(path, cancel, progress),
            Self::Duplicate { src } => duplicate_entry(src, cancel, progress).map(|_| ()),
            Self::Delete { path } => delete_permanent(path, cancel, progress),
            Self::Trash { path } => trash_entry(path, cancel, progress),
        }
    }
}

/// Run `job` on a named background thread, reporting progress.
/// The thread is detached; errors arrive as a final progress update.
pub fn spawn_op(job: OpJob, policy: ConflictPolicy) -> OpHandle {
    let (sender, receiver) = unbounded();
    let thread_sender = sender.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_thread = Arc::clone(&cancel);
    let kind = job.kind();
    let builder = std::thread::Builder::new().name(format!("rfiles-op-{kind:?}").to_lowercase());
    let spawned = builder.spawn(move || {
        let mut policy = policy;
        let result = job.run(&cancel_thread, &thread_sender, &mut policy);
        // Job functions emit their own final (done) progress on success;
        // only send a terminal update on error to avoid a zeroed 0/0 update.
        if let Err(err) = result {
            let _ = thread_sender.send_blocking(OpProgress::new(kind).with_error(&err));
        }
    });
    match spawned {
        Ok(_) => OpHandle {
            cancel,
            progress: receiver,
        },
        Err(err) => {
            let _ = sender.send_blocking(OpProgress::new(kind).with_error(&Error::io(err)));
            OpHandle {
                cancel,
                progress: receiver,
            }
        }
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::SeqCst) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn emit(progress: &Sender<OpProgress>, update: OpProgress) {
    let _ = progress.send_blocking(update);
}

/// Reject `src == dst` or `dst` inside `src` before touching disk.
fn check_not_self_copy(src: &Path, dst: &Path) -> Result<()> {
    // Lexical check after normalising "." / ".." components where possible.
    let src_norm = normalize_path(src);
    let dst_norm = normalize_path(dst);
    if src_norm == dst_norm || dst_norm.starts_with(&src_norm) {
        return Err(Error::invalid_path(
            dst,
            "destination is the source or inside the source",
        ));
    }
    Ok(())
}

fn normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn recreate_symlink(src: &Path, dst: &Path) -> Result<()> {
    let target = fs::read_link(src).map_err(|e| Error::io_path(src, e))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, dst).map_err(|e| Error::io_path(dst, e))?;
    #[cfg(not(unix))]
    {
        let _ = target;
        let _ = dst;
        return Err(Error::io_path(
            dst,
            std::io::Error::other("symlink not supported"),
        ));
    }
    Ok(())
}

/// Resolve a conflict for `dst`. Returns `Ok(None)` to skip,
/// `Ok(Some(path))` for the destination to use. With no explicit
/// decision and no sticky action, returns `AlreadyExists` instead of
/// silently replacing.
fn resolve_conflict(dst: &Path, policy: &mut ConflictPolicy) -> Result<Option<PathBuf>> {
    if fs::symlink_metadata(dst).is_err() {
        return Ok(Some(dst.to_path_buf()));
    }
    match policy.resolve_opt(None) {
        None => Err(Error::AlreadyExists {
            path: dst.to_path_buf(),
        }),
        Some(ConflictAction::Skip) => Ok(None),
        Some(ConflictAction::Rename) => Ok(Some(unique_copy_path(dst))),
        Some(ConflictAction::Replace) => Ok(Some(dst.to_path_buf())),
    }
}

pub fn copy_dir_or_file(
    src: &Path,
    dst: &Path,
    cancel: &AtomicBool,
    progress: &Sender<OpProgress>,
    policy: &mut ConflictPolicy,
) -> Result<()> {
    check_cancel(cancel)?;
    check_not_self_copy(src, dst)?;
    let metadata = fs::symlink_metadata(src).map_err(|e| Error::io_path(src, e))?;
    if metadata.file_type().is_symlink() {
        let Some(dst) = resolve_conflict(dst, policy)? else {
            emit(progress, OpProgress::new(OpKind::Copy).finished());
            return Ok(());
        };
        if let Some(parent) = dst.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
        }
        recreate_symlink(src, &dst)?;
        emit(
            progress,
            OpProgress {
                kind: OpKind::Copy,
                completed_items: 1,
                total_items: 1,
                current_path: Some(src.to_path_buf()),
                bytes_copied: 0,
                total_bytes: 0,
                done: true,
                cancelled: false,
                error: None,
            },
        );
        return Ok(());
    }
    let Some(dst) = resolve_conflict(dst, policy)? else {
        emit(progress, OpProgress::new(OpKind::Copy).finished());
        return Ok(());
    };
    if metadata.is_dir() {
        let (total_items, total_bytes) = count_tree(src)?;
        let mut done = 0_u64;
        let mut bytes = 0_u64;
        copy_tree(
            src,
            &dst,
            cancel,
            progress,
            &mut done,
            &mut bytes,
            total_items,
            total_bytes,
        )?;
        emit(
            progress,
            OpProgress {
                kind: OpKind::Copy,
                completed_items: total_items,
                total_items,
                current_path: Some(src.to_path_buf()),
                bytes_copied: bytes,
                total_bytes,
                done: true,
                cancelled: false,
                error: None,
            },
        );
    } else {
        emit(
            progress,
            OpProgress {
                kind: OpKind::Copy,
                completed_items: 0,
                total_items: 1,
                current_path: Some(src.to_path_buf()),
                bytes_copied: 0,
                total_bytes: metadata.len(),
                done: false,
                cancelled: false,
                error: None,
            },
        );
        check_cancel(cancel)?;
        if let Some(parent) = dst.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
        }
        fs::copy(src, &dst).map_err(|e| Error::io_path(src, e))?;
        emit(
            progress,
            OpProgress {
                kind: OpKind::Copy,
                completed_items: 1,
                total_items: 1,
                current_path: Some(src.to_path_buf()),
                bytes_copied: metadata.len(),
                total_bytes: metadata.len(),
                done: true,
                cancelled: false,
                error: None,
            },
        );
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal recursive copy helper keeps state explicit"
)]
fn copy_tree(
    src: &Path,
    dst: &Path,
    cancel: &AtomicBool,
    progress: &Sender<OpProgress>,
    completed: &mut u64,
    bytes: &mut u64,
    total_items: u64,
    total_bytes: u64,
) -> Result<()> {
    check_cancel(cancel)?;
    if fs::symlink_metadata(dst).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(Error::AlreadyExists {
            path: dst.to_path_buf(),
        });
    }
    fs::create_dir_all(dst).map_err(|e| Error::io_path(dst, e))?;
    let mut entries: Vec<PathBuf> = Vec::new();
    let read = fs::read_dir(src).map_err(|e| Error::io_path(src, e))?;
    for entry in read {
        let entry = entry.map_err(|e| Error::io_path(src, e))?;
        entries.push(entry.path());
    }
    entries.sort();
    for from in entries {
        check_cancel(cancel)?;
        let to = dst.join(
            from.file_name()
                .map_or_else(|| PathBuf::from("file"), PathBuf::from),
        );
        let metadata = fs::symlink_metadata(&from).map_err(|e| Error::io_path(&from, e))?;
        if fs::symlink_metadata(&to).is_ok()
            && fs::symlink_metadata(&to).is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(Error::AlreadyExists { path: to });
        }
        if metadata.is_dir() {
            copy_tree(
                &from,
                &to,
                cancel,
                progress,
                completed,
                bytes,
                total_items,
                total_bytes,
            )?;
        } else if metadata.file_type().is_symlink() {
            recreate_symlink(&from, &to)?;
            *completed += 1;
        } else {
            fs::copy(&from, &to).map_err(|e| Error::io_path(&from, e))?;
            *bytes += metadata.len();
            *completed += 1;
            emit(
                progress,
                OpProgress {
                    kind: OpKind::Copy,
                    completed_items: *completed,
                    total_items,
                    current_path: Some(from),
                    bytes_copied: *bytes,
                    total_bytes,
                    done: false,
                    cancelled: false,
                    error: None,
                },
            );
        }
    }
    Ok(())
}

fn count_tree(root: &Path) -> Result<(u64, u64)> {
    let mut items = 0_u64;
    let mut bytes = 0_u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(current) = stack.pop() {
        let metadata = fs::symlink_metadata(&current).map_err(|e| Error::io_path(&current, e))?;
        if metadata.is_dir() {
            let read = fs::read_dir(&current).map_err(|e| Error::io_path(&current, e))?;
            for entry in read {
                stack.push(entry.map_err(|e| Error::io_path(&current, e))?.path());
            }
        } else {
            items += 1;
            bytes += metadata.len();
        }
    }
    Ok((items, bytes))
}

pub fn move_dir_or_file(
    src: &Path,
    dst: &Path,
    cancel: &AtomicBool,
    progress: &Sender<OpProgress>,
    policy: &mut ConflictPolicy,
) -> Result<()> {
    check_cancel(cancel)?;
    check_not_self_copy(src, dst)?;
    let metadata = fs::symlink_metadata(src).map_err(|e| Error::io_path(src, e))?;
    if metadata.file_type().is_symlink() {
        let Some(dst) = resolve_conflict(dst, policy)? else {
            emit(progress, OpProgress::new(OpKind::Move).finished());
            return Ok(());
        };
        match fs::rename(src, &dst) {
            Ok(()) => {
                emit(
                    progress,
                    OpProgress {
                        kind: OpKind::Move,
                        completed_items: 1,
                        total_items: 1,
                        current_path: Some(src.to_path_buf()),
                        bytes_copied: 0,
                        total_bytes: 0,
                        done: true,
                        cancelled: false,
                        error: None,
                    },
                );
                return Ok(());
            }
            Err(err) if err.kind() == std::io::ErrorKind::CrossesDevices => {}
            Err(err) => return Err(Error::io_path(src, err)),
        }
        // Cross-device: recreate link (not target data), then remove source link.
        recreate_symlink(src, &dst)?;
        fs::remove_file(src).map_err(|e| Error::io_path(src, e))?;
        return Ok(());
    }
    let Some(dst) = resolve_conflict(dst, policy)? else {
        emit(progress, OpProgress::new(OpKind::Move).finished());
        return Ok(());
    };
    match fs::rename(src, &dst) {
        Ok(()) => {
            emit(
                progress,
                OpProgress {
                    kind: OpKind::Move,
                    completed_items: 1,
                    total_items: 1,
                    current_path: Some(src.to_path_buf()),
                    bytes_copied: 0,
                    total_bytes: 0,
                    done: true,
                    cancelled: false,
                    error: None,
                },
            );
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::CrossesDevices => {
            // Copy to the already-resolved dst without re-running
            // resolve_conflict: call the copy helpers directly via a
            // fresh policy that has no sticky action, but dst is free
            // or explicitly chosen, so use copy_dir_or_file with a
            // policy pre-seeded is not possible; instead copy_tree /
            // fs::copy directly here.
            if metadata.is_dir() {
                let (total_items, total_bytes) = count_tree(src)?;
                let mut done = 0_u64;
                let mut bytes = 0_u64;
                copy_tree(
                    src,
                    &dst,
                    cancel,
                    progress,
                    &mut done,
                    &mut bytes,
                    total_items,
                    total_bytes,
                )?;
            } else {
                if let Some(parent) = dst.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
                }
                fs::copy(src, &dst).map_err(|e| Error::io_path(src, e))?;
            }
            // Verify destination before deleting source.
            let dst_meta = fs::symlink_metadata(&dst).map_err(|e| Error::io_path(&dst, e))?;
            let ok = if metadata.is_dir() {
                dst_meta.is_dir()
            } else {
                dst_meta.len() == metadata.len()
            };
            if !ok {
                return Err(Error::io_path(
                    &dst,
                    std::io::Error::other("destination verification failed after copy"),
                ));
            }
            check_cancel(cancel)?;
            if metadata.is_dir() {
                fs::remove_dir_all(src).map_err(|e| Error::io_path(src, e))?;
            } else {
                fs::remove_file(src).map_err(|e| Error::io_path(src, e))?;
            }
            emit(
                progress,
                OpProgress {
                    kind: OpKind::Move,
                    completed_items: 1,
                    total_items: 1,
                    current_path: Some(src.to_path_buf()),
                    bytes_copied: metadata.len(),
                    total_bytes: metadata.len(),
                    done: true,
                    cancelled: false,
                    error: None,
                },
            );
            Ok(())
        }
        Err(err) => Err(Error::io_path(src, err)),
    }
}

pub fn rename_entry(
    src: &Path,
    dst: &Path,
    cancel: &AtomicBool,
    progress: &Sender<OpProgress>,
    policy: &mut ConflictPolicy,
) -> Result<()> {
    // Rename reuses move semantics with its own progress kind.
    check_cancel(cancel)?;
    move_dir_or_file(src, dst, cancel, progress, policy)
}

pub fn create_dir(path: &Path, cancel: &AtomicBool, progress: &Sender<OpProgress>) -> Result<()> {
    check_cancel(cancel)?;
    fs::create_dir_all(path).map_err(|e| Error::io_path(path, e))?;
    emit(
        progress,
        OpProgress {
            kind: OpKind::Mkdir,
            completed_items: 1,
            total_items: 1,
            current_path: Some(path.to_path_buf()),
            bytes_copied: 0,
            total_bytes: 0,
            done: true,
            cancelled: false,
            error: None,
        },
    );
    Ok(())
}

pub fn duplicate_entry(
    src: &Path,
    cancel: &AtomicBool,
    progress: &Sender<OpProgress>,
) -> Result<PathBuf> {
    check_cancel(cancel)?;
    let dst = unique_copy_path(src);
    let mut policy = ConflictPolicy::new();
    copy_dir_or_file(src, &dst, cancel, progress, &mut policy)?;
    Ok(dst)
}

pub fn delete_permanent(
    path: &Path,
    cancel: &AtomicBool,
    progress: &Sender<OpProgress>,
) -> Result<()> {
    check_cancel(cancel)?;
    let metadata = fs::symlink_metadata(path).map_err(|e| Error::io_path(path, e))?;
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path).map_err(|e| Error::io_path(path, e))?;
    } else {
        fs::remove_file(path).map_err(|e| Error::io_path(path, e))?;
    }
    emit(
        progress,
        OpProgress {
            kind: OpKind::Delete,
            completed_items: 1,
            total_items: 1,
            current_path: Some(path.to_path_buf()),
            bytes_copied: 0,
            total_bytes: 0,
            done: true,
            cancelled: false,
            error: None,
        },
    );
    Ok(())
}

fn trash_entry(path: &Path, cancel: &AtomicBool, progress: &Sender<OpProgress>) -> Result<()> {
    check_cancel(cancel)?;
    trash::move_to_trash(path)?;
    emit(
        progress,
        OpProgress {
            kind: OpKind::Trash,
            completed_items: 1,
            total_items: 1,
            current_path: Some(path.to_path_buf()),
            bytes_copied: 0,
            total_bytes: 0,
            done: true,
            cancelled: false,
            error: None,
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> Result<PathBuf> {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("rfiles-engine-test-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| Error::io_path(&dir, e))?;
        Ok(dir)
    }

    fn setup() -> Result<(PathBuf, Sender<OpProgress>, AtomicBool, ConflictPolicy)> {
        let dir = temp_dir()?;
        let (sender, _receiver) = unbounded();
        Ok((dir, sender, AtomicBool::new(false), ConflictPolicy::new()))
    }

    #[test]
    fn copy_file_and_dir() {
        match setup() {
            Ok((dir, sender, cancel, mut policy)) => {
                let src = dir.join("a.txt");
                let _ = fs::write(&src, b"hello");
                match copy_dir_or_file(&src, &dir.join("b.txt"), &cancel, &sender, &mut policy) {
                    Ok(()) => {
                        assert_eq!(fs::read(dir.join("b.txt")).map_or(0, |v| v.len()), 5)
                    }
                    Err(err) => panic!("copy failed: {err}"),
                }
                let tree = dir.join("tree");
                let _ = fs::create_dir_all(tree.join("sub"));
                let _ = fs::write(tree.join("sub/x.txt"), b"x");
                match copy_dir_or_file(&tree, &dir.join("tree2"), &cancel, &sender, &mut policy) {
                    Ok(()) => assert!(dir.join("tree2/sub/x.txt").exists()),
                    Err(err) => panic!("dir copy failed: {err}"),
                }
                let _ = fs::remove_dir_all(&dir);
            }
            Err(_err) => (),
        }
    }

    #[test]
    fn rename_create_duplicate_delete() {
        match setup() {
            Ok((dir, sender, cancel, mut policy)) => {
                let src = dir.join("old.txt");
                let _ = fs::write(&src, b"data");
                match rename_entry(&src, &dir.join("new.txt"), &cancel, &sender, &mut policy) {
                    Ok(()) => assert!(!src.exists() && dir.join("new.txt").exists()),
                    Err(err) => panic!("rename failed: {err}"),
                }
                match create_dir(&dir.join("made/nested"), &cancel, &sender) {
                    Ok(()) => assert!(dir.join("made/nested").is_dir()),
                    Err(err) => panic!("mkdir failed: {err}"),
                }
                match duplicate_entry(&dir.join("new.txt"), &cancel, &sender) {
                    Ok(dup) => assert!(dup.exists() && dup != dir.join("new.txt")),
                    Err(err) => panic!("duplicate failed: {err}"),
                }
                match delete_permanent(&dir.join("new.txt"), &cancel, &sender) {
                    Ok(()) => assert!(!dir.join("new.txt").exists()),
                    Err(err) => panic!("delete failed: {err}"),
                }
                let _ = fs::remove_dir_all(&dir);
            }
            Err(_err) => (),
        }
    }

    #[test]
    fn self_copy_and_move_rejected() {
        match setup() {
            Ok((dir, sender, cancel, mut policy)) => {
                let src = dir.join("a.txt");
                let _ = fs::write(&src, b"hello");
                assert!(copy_dir_or_file(&src, &src, &cancel, &sender, &mut policy).is_err());
                assert!(move_dir_or_file(&src, &src, &cancel, &sender, &mut policy).is_err());
                let tree = dir.join("tree");
                let _ = fs::create_dir_all(&tree);
                assert!(
                    copy_dir_or_file(&tree, &tree.join("inner"), &cancel, &sender, &mut policy)
                        .is_err()
                );
                assert_eq!(fs::read(&src).map_or(0, |v| v.len()), 5);
                let _ = fs::remove_dir_all(&dir);
            }
            Err(_err) => (),
        }
    }

    #[test]
    fn cancelled_and_spawn_op() {
        match temp_dir() {
            Ok(dir) => {
                let (sender, _receiver) = unbounded();
                let cancel = AtomicBool::new(true);
                assert!(
                    copy_dir_or_file(
                        &dir,
                        &dir.join("x"),
                        &cancel,
                        &sender,
                        &mut ConflictPolicy::new()
                    )
                    .is_err()
                );
                let target = dir.join("spawned");
                let handle = spawn_op(
                    OpJob::Mkdir {
                        path: target.clone(),
                    },
                    ConflictPolicy::new(),
                );
                let mut done = false;
                while let Ok(update) = handle.progress.try_recv() {
                    if update.done {
                        done = true;
                    }
                }
                // Thread may not have run yet; poll briefly via blocking recv.
                if !done && let Ok(update) = handle.progress.recv_blocking() {
                    done = update.done;
                }
                assert!(done);
                assert!(target.is_dir());
                let _ = fs::remove_dir_all(&dir);
            }
            Err(_err) => (),
        }
    }
}
