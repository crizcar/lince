//! Lists the installed apps. On Windows see `windows/list.rs`.

#[cfg(windows)]
#[path = "windows/list.rs"]
mod example;

#[cfg(windows)]
fn main() {
    example::main();
}

/// Name, id and what the results show under the name, tab-separated.
#[cfg(not(windows))]
fn main() {
    let start = std::time::Instant::now();
    let apps = lince_source_apps::AppSource::load();
    eprintln!("{} apps in {:?}", apps.len(), start.elapsed());
    apps.for_each_app(|name, id, subtitle| println!("{name}\t{id}\t{subtitle}"));
    let start = std::time::Instant::now();
    let changed = apps.refresh();
    eprintln!("refreshed in {:?}, changed: {changed}", start.elapsed());
}
