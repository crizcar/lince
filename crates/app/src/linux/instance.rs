//! One lince per session. The running one listens on a socket in the user's
//! runtime folder; a second one hands over what it was asked for and ends.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::{FlockOperation, flock};

use crate::Remote;

/// How long to wait for a lince that is just starting.
const PATIENCE: Duration = Duration::from_secs(3);
/// How long the other side may take to say its one byte.
const ANSWER: Duration = Duration::from_millis(500);
const DONE: u8 = b'k';

pub enum Instance {
    /// We are the one.
    First(Server),
    /// Another one took care of the request.
    Handed,
}

pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    /// Held for as long as we run; the system releases it if we crash.
    _lock: File,
}

/// A folder only this user can enter.
fn folder() -> std::io::Result<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir());
    let dir = match runtime {
        Some(dir) => dir.join("lince"),
        None => crate::config_io::home().join(".cache/lince/run"),
    };
    private_folder(&dir)?;
    Ok(dir)
}

fn private_folder(dir: &Path) -> std::io::Result<()> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    // Nobody else may be able to put a socket of theirs here.
    let meta = std::fs::symlink_metadata(dir)?;
    let ours = meta.uid() == rustix::process::getuid().as_raw();
    if !meta.is_dir() || !ours || meta.mode() & 0o077 != 0 {
        return Err(std::io::Error::other(format!(
            "{} is not a private folder",
            dir.display()
        )));
    }
    Ok(())
}

/// Become the running lince or hand `request` to it.
pub fn claim(request: Remote) -> std::io::Result<Instance> {
    claim_in(&folder()?, request)
}

fn claim_in(dir: &Path, request: Remote) -> std::io::Result<Instance> {
    let path = dir.join("socket");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(dir.join("lock"))?;
    let until = Instant::now() + PATIENCE;
    loop {
        if ask(&path, request).is_ok() {
            return Ok(Instance::Handed);
        }
        if flock(&lock, FlockOperation::NonBlockingLockExclusive).is_ok() {
            // Whoever left this socket is gone.
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            let listener = UnixListener::bind(&path)?;
            listener.set_nonblocking(true)?;
            return Ok(Instance::First(Server {
                listener,
                path,
                _lock: lock,
            }));
        }
        if Instant::now() > until {
            return Err(std::io::Error::other("the running lince does not answer"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn ask(path: &Path, request: Remote) -> std::io::Result<()> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.write_all(&[request as u8])?;
    let mut answer = [0];
    stream.read_exact(&mut answer)?;
    if answer[0] == DONE {
        Ok(())
    } else {
        Err(ErrorKind::InvalidData.into())
    }
}

impl Server {
    /// The next request, if any is waiting.
    pub fn accept(&self) -> Option<Remote> {
        loop {
            let (mut stream, _) = match self.listener.accept() {
                Ok(s) => s,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return None,
            };
            let mut read = || -> std::io::Result<Remote> {
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(ANSWER))?;
                stream.set_write_timeout(Some(ANSWER))?;
                let mut code = [0];
                stream.read_exact(&mut code)?;
                stream.write_all(&[DONE])?;
                Remote::from_code(code[0].into()).ok_or(ErrorKind::InvalidData.into())
            };
            match read() {
                Ok(request) => return Some(request),
                Err(e) => eprintln!("lince: bad request on the socket: {e}"),
            }
        }
    }
}

impl AsFd for Server {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.listener.as_fd()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_second_one_hands_over() {
        let dir = std::env::temp_dir().join(format!("lince-instance-{}", std::process::id()));
        private_folder(&dir).unwrap();
        // Left over from a crash.
        std::fs::write(dir.join("socket"), "").unwrap();
        let Ok(Instance::First(server)) = claim_in(&dir, Remote::Show) else {
            panic!("the first one runs");
        };
        assert!(server.accept().is_none());
        let other = {
            let dir = dir.clone();
            std::thread::spawn(move || claim_in(&dir, Remote::Screen))
        };
        let until = Instant::now() + Duration::from_secs(5);
        let request = loop {
            if let Some(r) = server.accept() {
                break r;
            }
            assert!(Instant::now() < until, "no request");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(request, Remote::Screen);
        assert!(matches!(other.join().unwrap(), Ok(Instance::Handed)));
        drop(server);
        assert!(matches!(
            claim_in(&dir, Remote::Show),
            Ok(Instance::First(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_open_to_others_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("lince-open-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(private_folder(&dir).is_err());
        std::fs::remove_dir(&dir).unwrap();
    }
}
