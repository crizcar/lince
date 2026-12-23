//! See `windows/demo.rs`; there is no version for other systems yet.

#[cfg(windows)]
#[path = "windows/demo.rs"]
mod example;

fn main() {
    #[cfg(windows)]
    example::main();
}
