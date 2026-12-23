//! Wakes the main loop from another thread.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Arc;

use rustix::event::{EventfdFlags, eventfd};

/// Poll it for reading. Clones wake the same loop.
#[derive(Clone, Debug)]
pub struct Wake(Arc<OwnedFd>);

impl Wake {
    pub fn new() -> std::io::Result<Wake> {
        let fd = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?;
        Ok(Wake(Arc::new(fd)))
    }

    pub fn wake(&self) {
        // Only fails when the counter is full: the loop is waking up already.
        let _ = rustix::io::write(&self.0, &1u64.to_ne_bytes());
    }

    /// Call it before looking at what the threads left.
    pub fn clear(&self) {
        // Fails when there was no wake-up.
        let _ = rustix::io::read(&self.0, &mut [0u8; 8]);
    }
}

impl AsFd for Wake {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
