fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--picker") {
        let spec = rfiles::portal::PickerSpec::from_args(&args);
        rfiles::ui::run_picker(spec);
    } else if args.iter().any(|a| a == "--portal-daemon") {
        if let Err(err) = rfiles::portal::run_daemon() {
            log::error!("Portal daemon exited with error: {err}");
            std::process::exit(1);
        }
    } else {
        let initial_dir = args
            .iter()
            .find(|a| !a.starts_with('-'))
            .map(std::path::PathBuf::from);
        rfiles::ui::run_browser(initial_dir);
    }
}
