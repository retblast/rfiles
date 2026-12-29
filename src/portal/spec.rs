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

    /// CLI `--mode` value accepted by `from_name`.
    pub fn as_name(&self) -> &'static str {
        match self {
            Self::OpenFile => "open-file",
            Self::OpenFiles => "open-files",
            Self::SaveFile => "save-file",
            Self::SaveFiles => "save-files",
            Self::SelectFolder => "select-folder",
            Self::SelectFolders => "select-folders",
        }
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
            let raw = args[i].as_str();
            // Split `--flag=value` into flag and inline value.
            let (flag, inline): (&str, Option<String>) = match raw.split_once('=') {
                Some((name, v)) if name.starts_with("--") => (name, Some(v.to_owned())),
                _ => (raw, None),
            };
            let value = |i: &mut usize| -> Option<String> {
                if let Some(v) = &inline {
                    return Some(v.clone());
                }
                let next = args.get(*i + 1)?;
                if next.starts_with("--") {
                    return None;
                }
                *i += 1;
                Some(next.clone())
            };
            match flag {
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
                "--multiple" => multiple_flag = Some(parse_bool_flag(inline.as_deref(), true)),
                "--no-multiple" => multiple_flag = Some(parse_bool_flag(inline.as_deref(), false)),
                "--directory" => directory_flag = Some(parse_bool_flag(inline.as_deref(), true)),
                "--no-directory" => {
                    directory_flag = Some(parse_bool_flag(inline.as_deref(), false))
                }
                _ => {}
            }
            i += 1;
        }
        spec.directory_only = directory_flag.unwrap_or_else(|| spec.mode.is_directory());
        spec.multiple = multiple_flag.unwrap_or_else(|| spec.mode.is_multiple());
        spec
    }

    /// Serialise to CLI args accepted by `from_args`, starting with `--picker`.
    ///
    /// Filters and `active_filter` have no CLI representation, so they are
    /// not emitted. `directory_only` / `multiple` are always emitted
    /// (`--directory` / `--no-directory`, `--multiple` / `--no-multiple`)
    /// so explicit `false` overrides mode defaults in `from_args`.
    pub fn to_cli_args(&self) -> Vec<String> {
        let mut args: Vec<String> = vec![
            "--picker".to_owned(),
            "--mode".to_owned(),
            self.mode.as_name().to_owned(),
        ];
        if let Some(dir) = &self.initial_dir {
            args.push("--dir".to_owned());
            args.push(dir.to_string_lossy().into_owned());
        }
        if let Some(name) = &self.current_name {
            args.push("--name".to_owned());
            args.push(name.clone());
        }
        if let Some(label) = &self.accept_label {
            args.push("--accept-label".to_owned());
            args.push(label.clone());
        }
        if !self.title.is_empty() {
            args.push("--title".to_owned());
            args.push(self.title.clone());
        }
        args.push(if self.directory_only {
            "--directory".to_owned()
        } else {
            "--no-directory".to_owned()
        });
        args.push(if self.multiple {
            "--multiple".to_owned()
        } else {
            "--no-multiple".to_owned()
        });
        args
    }
}

fn parse_bool_flag(inline: Option<&str>, default: bool) -> bool {
    match inline {
        None => default,
        Some("true") => true,
        Some("false") => false,
        Some(_) => default,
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

    /// One `file://` URI per path, percent-encoded, each on its own line.
    pub fn format_uri_lines(&self) -> String {
        self.paths
            .iter()
            .map(|path| format!("file://{}", percent_encode_path(path)))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Parse lines produced by `format_uri_lines`. Blank lines are skipped.
    /// Lines without a `file://` prefix are ignored. Percent-encoded
    /// bytes are decoded; malformed escapes are left as-is.
    pub fn parse_uri_lines(text: &str) -> Self {
        let paths = text
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                line.strip_prefix("file://").map(percent_decode)
            })
            .map(PathBuf::from)
            .collect();
        Self {
            paths,
            current_filter: None,
        }
    }
}

fn percent_encode_path(path: &std::path::Path) -> String {
    #[cfg(unix)]
    let bytes: &[u8] = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    #[cfg(not(unix))]
    let bytes: &[u8] = path.to_string_lossy().as_bytes();
    let mut out = String::new();
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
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
    fn cli_args_round_trip() {
        let original = PickerSpec::from_args(&args(&[
            "--picker",
            "--mode",
            "save-files",
            "--dir",
            "/tmp/docs",
            "--name",
            "report.txt",
            "--accept-label",
            "Save",
            "--title",
            "Save files",
            "--directory",
        ]));
        let reparsed = PickerSpec::from_args(&original.to_cli_args());
        assert_eq!(original, reparsed);
        // Default spec round-trips too.
        let default_spec = PickerSpec::from_args(&args(&["--picker"]));
        assert_eq!(
            default_spec,
            PickerSpec::from_args(&default_spec.to_cli_args())
        );
    }

    #[test]
    fn uri_lines_round_trip() {
        let selection = PickerSelection {
            paths: vec![
                PathBuf::from("/tmp/plain file.txt"),
                PathBuf::from("/home/user/caf\u{e9} & 100%.png"),
                PathBuf::from("/"),
            ],
            current_filter: None,
        };
        let text = selection.format_uri_lines();
        assert!(text.lines().all(|line| line.starts_with("file://")));
        assert!(text.contains("%20"));
        assert_eq!(PickerSelection::parse_uri_lines(&text), selection);
    }

    #[test]
    fn parse_uri_lines_skips_blank_and_non_uri() {
        let parsed = PickerSelection::parse_uri_lines(
            "\nfile:///tmp/a%20b.txt\nnot-a-uri\nfile:///tmp/c.txt\n",
        );
        assert_eq!(
            parsed.paths,
            vec![PathBuf::from("/tmp/a b.txt"), PathBuf::from("/tmp/c.txt")]
        );
    }

    #[test]
    fn no_directory_and_no_multiple_round_trip_over_mode_defaults() {
        let original = PickerSpec::from_args(&args(&["--mode", "select-folders"]));
        assert!(original.directory_only && original.multiple);
        let forced = PickerSpec {
            directory_only: false,
            multiple: false,
            ..original.clone()
        };
        let reparsed = PickerSpec::from_args(&forced.to_cli_args());
        assert_eq!(forced, reparsed);
        assert!(!reparsed.directory_only);
        assert!(!reparsed.multiple);
        let direct = PickerSpec::from_args(&args(&[
            "--mode",
            "select-folders",
            "--no-directory",
            "--no-multiple",
        ]));
        assert!(!direct.directory_only);
        assert!(!direct.multiple);
    }

    #[test]
    fn flag_equals_value_and_dash_dash_next_token_rejected() {
        let spec = PickerSpec::from_args(&args(&[
            "--mode=save-file",
            "--dir=/tmp/docs",
            "--title=Save file",
            "--multiple=true",
        ]));
        assert_eq!(spec.mode, PickerMode::SaveFile);
        assert_eq!(spec.initial_dir, Some(PathBuf::from("/tmp/docs")));
        assert_eq!(spec.title, "Save file");
        assert!(spec.multiple);
        let spec = PickerSpec::from_args(&args(&["--dir", "--title", "Hi", "--name", "--bogus"]));
        assert_eq!(spec.initial_dir, None);
        assert_eq!(spec.title, "Hi");
        assert_eq!(spec.current_name, None);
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
