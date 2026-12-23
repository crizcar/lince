//! Following file changes with FSEvents.

pub(crate) use crate::unix::{Event, start_run};

/// Report changed folders to `to` until its `stop` is set. An error means
/// changes cannot be followed: the caller then compares the tree now and then.
pub(crate) fn watch(to: &mut crate::unix::Follower<'_>) -> std::io::Result<()> {
    let _ = (to.root, to.stop.fd());
    to.for_each_folder(&mut |_| {});
    Err(std::io::ErrorKind::Unsupported.into())
}
