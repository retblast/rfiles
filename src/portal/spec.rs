//! Picker specification: CLI args and the result a picker returns.

use super::filter::FileFilter;
use std::path::PathBuf;

/// Which kind of selection the picker performs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PickerMode {
    #[default]
    OpenFile,
    OpenFiles,
    SaveFile,
    SaveFiles,
    SelectFolder,
    SelectFolders,
}

impl PickerMode {
    /// Parse a `--mode` value. Accepts the variant name and common aliases.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "open-file" | "OpenFile" => Some(Self::OpenFile),
            "open-files" | "OpenFiles" => Some(Self::OpenFiles),
            "save-file" | "SaveFile" => Some(Self::SaveFile),
            "save-files" | "SaveFiles" => Some(Self::SaveFiles),
            "select-folder" | "SelectFolder" => Some(Self::SelectFolder),
            "select-folders" | "SelectFolders" => Some(Self::SelectFolders),
            _ => None,
        }
    }

    /// True for modes that pick directories instead of files.
    pub fn is_directory(&self) -> bool {
        matches!(self, Self::SelectFolder | Self::SelectFolders)
    }

    /// True for modes that allow more than one selection.
    pub fn is_multiple(&self) -> bool {
        matches!(
            self,
            Self::OpenFiles | Self::SaveFiles | Self::SelectFolders
        )
    }
}

/// Everything the picker UI needs to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerSpec {
    pub mode: PickerMode,
    pub title: String,
    pub accept_label: Option<String>,
    pub initial_dir: Option<PathBuf>,
    pub current_name: Option<String>,
    pub filters: Vec<FileFilter>,
    pub active_filter: usize,
    pub directory_only: bool,
    pub multiple: bool,
}

impl Default for PickerSpec {
    fn default() -> Self {
        Self {
            mode: PickerMode::OpenFile,
            title: String::new(),
            accept_label: None,
            initial_dir: None,
            current_name: None,
            filters: vec![FileFilter::all_files()],
            active_filter: 0,
            directory_only: false,
            multiple: false,
        }
    }
}

impl PickerSpec {
    /// Build a spec from CLI args (without argv[0]).
    ///
    /// Recognised flags: `--picker`, `--mode <name>`, `--dir <path>`,
    /// `--name <name>`, `--accept-label <label>`, `--multiple`,
    /// `--directory`, `--title <title>`. Unknown flags and bare values
    /// are ignored; missing flag values leave the default in place.
    /// Mode-derived `directory_only` / `multiple` defaults are applied
    /// unless the corresponding flag was given.
    pub fn from_args(args: &[String]) -> Self {
        let mut spec = Self::default();
        let mut multiple_flag: Option<bool> = None;
        let mut directory_flag: Option<bool> = None;
        let mut i = 0;
        while i < args.len() {
            let value = |i: &mut usize| -> Option<String> {
                *i += 1;
                args.get(*i).cloned()
            };
            match args[i].as_str() {
                "--picker" => {}
                "--mode" => {
                    if let Some(v) = value(&mut i)
                        && let Some(m) = PickerMode::from_name(&v)
                    {
                        spec.mode = m;
                    }
                }
                "--dir" => {
                    if let Some(v) = value(&mut i) {
                        spec.initial_dir = Some(PathBuf::from(v));
                    }
                }
                "--name" => {
                    if let Some(v) = value(&mut i) {
                        spec.current_name = Some(v);
                    }
                }
                "--accept-label" => {
                    if let Some(v) = value(&mut i) {
                        spec.accept_label = Some(v);
                    }
                }
                "--title" => {
                    if let Some(v) = value(&mut i) {
                        spec.title = v;
                    }
                }
                "--multiple" => multiple_flag = Some(true),
                "--directory" => directory_flag = Some(true),
                _ => {}
            }
            i += 1;
        }
        spec.directory_only = directory_flag.unwrap_or_else(|| spec.mode.is_directory());
        spec.multiple = multiple_flag.unwrap_or_else(|| spec.mode.is_multiple());
        spec
    }
}

/// The result of an accepted picker run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerSelection {
    pub paths: Vec<PathBuf>,
    pub current_filter: Option<usize>,
}

impl PickerSelection {
    pub fn single(path: impl Into<PathBuf>) -> Self {
        Self {
            paths: vec![path.into()],
            current_filter: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn defaults_are_open_file() {
        let spec = PickerSpec::from_args(&args(&["--picker"]));
        assert_eq!(spec.mode, PickerMode::OpenFile);
        assert!(!spec.directory_only);
        assert!(!spec.multiple);
        assert_eq!(spec.filters.len(), 1);
    }

    #[test]
    fn parses_all_flags() {
        let spec = PickerSpec::from_args(&args(&[
            "--picker",
            "--mode",
            "save-file",
            "--dir",
            "/tmp/docs",
            "--name",
            "report.txt",
            "--accept-label",
            "Save",
            "--title",
            "Save file",
        ]));
        assert_eq!(spec.mode, PickerMode::SaveFile);
        assert_eq!(spec.initial_dir, Some(PathBuf::from("/tmp/docs")));
        assert_eq!(spec.current_name.as_deref(), Some("report.txt"));
        assert_eq!(spec.accept_label.as_deref(), Some("Save"));
        assert_eq!(spec.title, "Save file");
    }

    #[test]
    fn directory_mode_derives_flags() {
        let spec = PickerSpec::from_args(&args(&["--mode", "select-folders"]));
        assert!(spec.directory_only);
        assert!(spec.multiple);
    }

    #[test]
    fn explicit_flags_override_and_missing_value_is_safe() {
        let spec = PickerSpec::from_args(&args(&["--mode", "open-files", "--dir"]));
        assert_eq!(spec.mode, PickerMode::OpenFiles);
        assert!(spec.multiple);
        assert_eq!(spec.initial_dir, None);
        let spec = PickerSpec::from_args(&args(&["--bogus", "value"]));
        assert_eq!(spec.mode, PickerMode::OpenFile);
    }
}
