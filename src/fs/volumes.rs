use std::fs;
use std::path::PathBuf;

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    pub label: String,
    pub mount_point: PathBuf,
    pub device: String,
    pub fs_type: String,
    pub is_removable: bool,
}

fn unescape(input: &str) -> String {
    input
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn label_for(device: &str, mount_point: &str) -> String {
    mount_point
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|part| !part.is_empty())
        .map_or_else(|| device.to_owned(), str::to_owned)
}

pub fn parse_proc_mounts(content: &str) -> Vec<Volume> {
    content
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let device = parts.next()?;
            let mount = parts.next()?;
            let fs_type = parts.next()?;
            let mount_point = unescape(mount);
            let is_removable = matches!(fs_type, "vfat" | "exfat" | "ntfs" | "fuseblk")
                || mount_point.starts_with("/media/")
                || mount_point.starts_with("/run/media/");
            Some(Volume {
                label: label_for(device, &mount_point),
                mount_point: PathBuf::from(mount_point),
                device: unescape(device),
                fs_type: fs_type.to_owned(),
                is_removable,
            })
        })
        .collect()
}

pub fn list_volumes() -> Result<Vec<Volume>> {
    let content = fs::read_to_string("/proc/mounts").map_err(|source| {
        log::warn!("failed to read /proc/mounts: {source}");
        crate::Error::io(source)
    })?;
    Ok(parse_proc_mounts(&content))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mount_lines() {
        let volumes = parse_proc_mounts(
            "/dev/sda1 / ext4 rw,relatime 0 0\n/dev/sdb1 /media/My\\040Disk vfat rw 0 0\n",
        );
        assert_eq!(volumes.len(), 2);
        assert_eq!(volumes[1].mount_point, PathBuf::from("/media/My Disk"));
        assert!(volumes[1].is_removable);
        assert!(!volumes[0].is_removable);
    }

    #[test]
    fn skips_blank_lines() {
        assert!(parse_proc_mounts("\n\n").is_empty());
    }
}
