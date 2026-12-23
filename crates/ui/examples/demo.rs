//! See `windows/demo.rs` and `macos/demo.rs`; there is no version for other
//! systems yet.

#[cfg(windows)]
#[path = "windows/demo.rs"]
mod example;
#[cfg(target_os = "macos")]
#[path = "macos/demo.rs"]
mod example;

fn main() {
    #[cfg(any(windows, target_os = "macos"))]
    example::main();
}
