//! See `windows/try.rs`; there is no version for other systems yet.

#[cfg(windows)]
#[path = "windows/try.rs"]
mod example;

fn main() {
    #[cfg(windows)]
    example::main();
}
