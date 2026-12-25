#![windows_subsystem = "windows"]

fn main() {
    // GUI-subsystem binary: no console window is ever attached. All diagnostics go to the log file;
    // use tme-cli.exe for interactive checks.
    std::process::exit(tme::runtime::run_background());
}
