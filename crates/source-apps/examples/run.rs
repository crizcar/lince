//! Opens apps and files. On Windows see `windows/run.rs`; elsewhere:
//! `run open|reveal <path>`, where an app is its `.desktop` file or bundle.

#[cfg(windows)]
#[path = "windows/run.rs"]
mod example;

#[cfg(windows)]
fn main() {
    example::main();
}

#[cfg(not(windows))]
fn main() {
    use lince_core::{Action, Activation};
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [how, path] = args.as_slice() else {
        eprintln!("usage: run open|reveal <path>");
        std::process::exit(2);
    };
    let how = match how.as_str() {
        "reveal" => Activation::RevealInFolder,
        _ => Activation::Open,
    };
    let action = if path.ends_with(".desktop") || path.ends_with(".app") {
        Action::Launch {
            path: path.into(),
            args: None,
        }
    } else {
        Action::OpenPath(path.into())
    };
    if let Err(e) = lince_source_apps::launch::execute(&action, how) {
        eprintln!("{e}");
        std::process::exit(1);
    }
    // Files are opened from another thread.
    std::thread::sleep(std::time::Duration::from_secs(3));
}
