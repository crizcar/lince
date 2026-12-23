//! See `windows/list.rs`; there is no version for other systems yet.

#[cfg(windows)]
#[path = "windows/list.rs"]
mod example;

fn main() {
    #[cfg(windows)]
    example::main();
}
