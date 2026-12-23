//! One lince per user: the first one holds a lock and listens on a socket,
//! any other hands over what it was asked for and exits.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::Remote;

/// Held by the running lince.
pub struct Instance {
    _lock: File,
    listener: Option<UnixListener>,
}

pub enum Claim {
    First(Instance),
    /// Another one runs and got the message (or the error).
    Other(io::Result<()>),
}

fn socket_path(dir: &Path) -> PathBuf {
    dir.join("lince.sock")
}

/// Become the running lince, or send `remote` to it. `dir` is the user's own.
pub fn claim(dir: &Path, remote: Remote) -> io::Result<Claim> {
    fs::create_dir_all(dir)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lince.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(Claim::Other(send(dir, remote))),
        Err(fs::TryLockError::Error(e)) => return Err(e),
    }
    // We hold the lock, so a socket here was left by a lince that is gone.
    let path = socket_path(dir);
    let _ = fs::remove_file(&path);
    let listener = UnixListener::bind(&path).and_then(|l| {
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        l.set_nonblocking(true)?;
        Ok(l)
    });
    if let Err(e) = &listener {
        eprintln!("lince: --toggle and --screen will not work: {e}");
    }
    Ok(Claim::First(Instance {
        _lock: lock,
        listener: listener.ok(),
    }))
}

fn send(dir: &Path, remote: Remote) -> io::Result<()> {
    // The other one may still be starting.
    let mut last = None;
    for _ in 0..20 {
        match UnixStream::connect(socket_path(dir)) {
            Ok(mut s) => return s.write_all(&[remote as u8]),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(last.unwrap_or_else(|| io::ErrorKind::TimedOut.into()))
}

impl Instance {
    /// Call `f` on the main thread for every request.
    pub fn listen(self, f: impl Fn(Remote) + 'static) {
        let Some(listener) = &self.listener else {
            // Keep the lock for as long as the process lives.
            std::mem::forget(self);
            return;
        };
        let fd = listener.as_raw_fd();
        lince_core::macos::on_readable(fd, move || {
            while let Some(remote) = self.accept() {
                if let Some(remote) = remote {
                    f(remote);
                }
            }
        });
    }

    /// The next request; `Some(None)` if it made no sense, `None` if there is
    /// no more.
    fn accept(&self) -> Option<Option<Remote>> {
        let (mut stream, _) = self.listener.as_ref()?.accept().ok()?;
        let mut code = [0];
        // Never wait long for somebody who connects and says nothing. macOS
        // refuses these once the other side closed, and then reading does not
        // wait anyway.
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let read = stream.read_exact(&mut code);
        Some(read.ok().and_then(|()| Remote::from_code(code[0].into())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_second_one_talks_to_the_first() {
        // Short: socket paths have a low limit.
        let dir = PathBuf::from(format!("/tmp/lince-test-{}", std::process::id()));
        let Claim::First(first) = claim(&dir, Remote::Show).unwrap() else {
            panic!("somebody else holds the lock");
        };
        for remote in [Remote::Toggle, Remote::Screen] {
            assert!(matches!(claim(&dir, remote).unwrap(), Claim::Other(Ok(()))));
            assert_eq!(first.accept(), Some(Some(remote)));
        }
        assert_eq!(first.accept(), None);
        UnixStream::connect(socket_path(&dir))
            .and_then(|mut s| s.write_all(&[200]))
            .unwrap();
        assert_eq!(first.accept(), Some(None));
        // A lince that died leaves its socket behind.
        drop(first);
        assert!(matches!(
            claim(&dir, Remote::Show).unwrap(),
            Claim::First(_)
        ));
        let _ = fs::remove_dir_all(&dir);
    }
}
