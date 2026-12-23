//! See `windows/run.rs`; there is no version for other systems yet.

#[cfg(windows)]
#[path = "windows/run.rs"]
mod example;

fn main() {
    #[cfg(windows)]
    example::main();
}
