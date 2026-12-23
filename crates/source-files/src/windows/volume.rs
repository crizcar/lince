//! Win32 I/O: volume discovery, MFT enumeration and journal reads.
//!
//! The volume handle is opened for overlapped I/O so every request can be
//! abandoned when the stop event fires (`CancelIoEx`), which is how
//! [`crate::FileSource::stop`] unblocks the journal watcher.

use std::ffi::c_void;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GetLastError, HANDLE, WAIT_OBJECT_0, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetLogicalDrives, GetVolumeInformationW, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_GET_NTFS_VOLUME_DATA, FSCTL_QUERY_USN_JOURNAL,
    FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0, NTFS_VOLUME_DATA_BUFFER, READ_USN_JOURNAL_DATA_V0,
    USN_JOURNAL_DATA_V0,
};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{HSTRING, PCWSTR};

use crate::index::VolumeIndex;
use crate::usn;

const DRIVE_FIXED: u32 = 3;
/// `ERROR_HANDLE_EOF`: end of the MFT enumeration.
pub const ERROR_HANDLE_EOF: u32 = 38;
/// `ERROR_INVALID_DATA`: the kernel answered with something we cannot parse.
pub const ERROR_INVALID_DATA: u32 = 13;
/// `ERROR_OPERATION_ABORTED`: reported for a request cancelled by `stop`.
pub const ERROR_OPERATION_ABORTED: u32 = 995;
pub const ERROR_JOURNAL_NOT_ACTIVE: u32 = 1179;
pub const ERROR_JOURNAL_DELETE_IN_PROGRESS: u32 = 1178;
pub const ERROR_JOURNAL_ENTRY_DELETED: u32 = 1181;

/// I/O buffer size in 8-byte words (64 KiB), aligned for USN records.
pub const BUF_WORDS: usize = 8 * 1024;

/// An owned kernel handle, closed on drop.
#[derive(Debug)]
pub struct Handle(HANDLE);

// SAFETY: a kernel handle is just an opaque value usable from any thread.
unsafe impl Send for Handle {}
// SAFETY: as above; all operations we do on it are thread-safe kernel calls.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: we own the handle and close it exactly once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// A Win32 event object.
#[derive(Debug)]
pub struct Event(Handle);

impl Event {
    /// Create an unnamed, initially non-signalled event. The error carries
    /// the real `GetLastError` code.
    pub fn new(manual_reset: bool) -> Result<Event, IoError> {
        // SAFETY: plain unnamed event creation, no pointers passed.
        unsafe { CreateEventW(None, manual_reset, false, PCWSTR::null()) }
            .map(|h| Event(Handle(h)))
            .map_err(|e| win32(&e))
    }
    pub fn set(&self) {
        // SAFETY: valid event handle owned by self.
        let _ = unsafe { SetEvent(self.0.0) };
    }
    /// Wait up to `ms` milliseconds; `true` if signalled.
    pub fn wait(&self, ms: u32) -> bool {
        // SAFETY: valid event handle owned by self.
        unsafe { WaitForSingleObject(self.0.0, ms) == WAIT_OBJECT_0 }
    }
    fn raw(&self) -> HANDLE {
        self.0.0
    }
}

/// Letters of fixed NTFS volumes, e.g. `['C', 'D']`.
pub fn ntfs_volumes() -> Vec<char> {
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u8 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i) as char;
        let root = HSTRING::from(format!("{letter}:\\"));
        // SAFETY: `root` is a valid NUL-terminated wide string.
        if unsafe { GetDriveTypeW(&root) } != DRIVE_FIXED {
            continue;
        }
        let mut fs = [0u16; 32];
        // SAFETY: valid root string; buffers are local and sized by the slices.
        let ok = unsafe { GetVolumeInformationW(&root, None, None, None, None, Some(&mut fs)) };
        if ok.is_err() {
            continue;
        }
        let len = fs.iter().position(|&c| c == 0).unwrap_or(fs.len());
        if String::from_utf16_lossy(&fs[..len]).eq_ignore_ascii_case("NTFS") {
            out.push(letter);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoError {
    /// The stop event fired; the request was cancelled.
    Stopped,
    /// Win32 error code.
    Win32(u32),
}

impl IoError {
    /// Win32 error code, for the UI to report.
    pub fn code(self) -> u32 {
        match self {
            IoError::Stopped => ERROR_OPERATION_ABORTED,
            IoError::Win32(c) => c,
        }
    }
}

/// Technical text for logs only: the UI translates the error kind instead.
impl std::fmt::Display for IoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IoError::Stopped => f.write_str("stopped"),
            IoError::Win32(c) => write!(f, "{}", windows::core::Error::from(WIN32_ERROR(*c))),
        }
    }
}

fn win32(e: &windows::core::Error) -> IoError {
    IoError::Win32(WIN32_ERROR::from_error(e).map_or(e.code().0 as u32, |w| w.0))
}

#[derive(Debug, Clone, Copy)]
pub struct Journal {
    pub id: u64,
    /// Oldest USN still in the journal.
    pub first_usn: i64,
    pub next_usn: i64,
}

#[cfg(test)]
thread_local! {
    /// Journal reads issued by this thread (wakeup measurements).
    pub static JOURNAL_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// An open NTFS volume (`\\.\C:`).
pub struct Volume {
    handle: Handle,
    io_event: Event,
    /// Follow the journal without administrator rights (measurements only).
    #[cfg(test)]
    unprivileged: bool,
}

/// View a word buffer as bytes (keeps the 8-byte alignment USN records need).
pub fn as_bytes_mut(words: &mut [u64]) -> &mut [u8] {
    // SAFETY: u8 has no alignment or validity requirements; the length in
    // bytes covers exactly the same allocation.
    unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), words.len() * 8) }
}

impl Volume {
    pub fn open(letter: char) -> Result<Volume, IoError> {
        Volume::open_with(letter, GENERIC_READ.0)
    }

    /// Open for [`Volume::journal`] and [`Volume::read_journal`] only, which
    /// Windows also serves to ordinary users (without names of files they
    /// cannot see).
    #[cfg(test)]
    pub fn open_unprivileged(letter: char) -> Result<Volume, IoError> {
        let traverse = windows::Win32::Storage::FileSystem::FILE_TRAVERSE.0;
        let mut v = Volume::open_with(letter, traverse)?;
        v.unprivileged = true;
        Ok(v)
    }

    fn open_with(letter: char, access: u32) -> Result<Volume, IoError> {
        let path = HSTRING::from(format!(r"\\.\{letter}:"));
        // SAFETY: valid path string; no security attributes or template.
        let h = unsafe {
            CreateFileW(
                &path,
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .map_err(|e| win32(&e))?;
        let handle = Handle(h);
        let io_event = Event::new(true)?;
        Ok(Volume {
            handle,
            io_event,
            #[cfg(test)]
            unprivileged: false,
        })
    }

    /// Issue one FSCTL and wait for it, or cancel it if `stop` fires.
    /// Returns the number of bytes written to `out`.
    fn ioctl<T>(
        &self,
        code: u32,
        input: Option<&T>,
        out: &mut [u8],
        stop: &Event,
    ) -> Result<usize, IoError> {
        let mut ov = OVERLAPPED {
            hEvent: self.io_event.raw(),
            ..Default::default()
        };
        let (in_ptr, in_len) = match input {
            Some(t) => (Some(t as *const T as *const c_void), size_of::<T>() as u32),
            None => (None, 0),
        };
        let mut got = 0u32;
        // SAFETY: input/output pointers are valid for the given sizes and,
        // together with `ov`, outlive the request: we always wait for it to
        // finish (GetOverlappedResult with wait=true) before returning.
        let r = unsafe {
            DeviceIoControl(
                self.handle.0,
                code,
                in_ptr,
                in_len,
                Some(out.as_mut_ptr().cast()),
                out.len() as u32,
                None,
                Some(&mut ov),
            )
        };
        if let Err(e) = r {
            if e.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(win32(&e));
            }
            let handles = [self.io_event.raw(), stop.raw()];
            // SAFETY: both handles are valid events owned by live objects.
            let w = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
            if w != WAIT_OBJECT_0 {
                // Index 1 is the stop event; anything else (WAIT_FAILED) is a
                // real error, whose code must be read before the calls below.
                let why = if w.0 == WAIT_OBJECT_0.0 + 1 {
                    IoError::Stopped
                } else {
                    // SAFETY: reads the calling thread's last error, no pointers.
                    IoError::Win32(unsafe { GetLastError() }.0)
                };
                // SAFETY: cancels only this request; `ov` is still alive and we
                // wait below until the kernel is done with it.
                let _ = unsafe { CancelIoEx(self.handle.0, Some(&ov)) };
                // SAFETY: same request; blocks until cancellation completes.
                let _ = unsafe { GetOverlappedResult(self.handle.0, &ov, &mut got, true) };
                return Err(why);
            }
        }
        // SAFETY: the request was issued with `ov`, which is still alive.
        unsafe { GetOverlappedResult(self.handle.0, &ov, &mut got, true) }
            .map_err(|e| win32(&e))?;
        Ok(got as usize)
    }

    pub fn journal(&self, stop: &Event) -> Result<Journal, IoError> {
        let mut words = [0u64; size_of::<USN_JOURNAL_DATA_V0>().div_ceil(8) + 1];
        let n = self.ioctl::<()>(
            FSCTL_QUERY_USN_JOURNAL,
            None,
            as_bytes_mut(&mut words),
            stop,
        )?;
        if n < 24 {
            return Err(IoError::Win32(ERROR_JOURNAL_NOT_ACTIVE));
        }
        // Fields: UsnJournalID u64, FirstUsn i64, NextUsn i64, ...
        Ok(Journal {
            id: words[0],
            first_usn: words[1] as i64,
            next_usn: words[2] as i64,
        })
    }

    /// Number of MFT records (an upper bound for the index size).
    pub fn mft_records(&self, stop: &Event) -> Option<usize> {
        let data = self.ntfs_data(stop)?;
        let per = data.BytesPerFileRecordSegment.max(1) as i64;
        usize::try_from(data.MftValidDataLength / per).ok()
    }

    /// Serial number of the volume (tells two disks with the same letter apart).
    pub fn serial(&self, stop: &Event) -> Option<u64> {
        Some(self.ntfs_data(stop)?.VolumeSerialNumber as u64)
    }

    fn ntfs_data(&self, stop: &Event) -> Option<NTFS_VOLUME_DATA_BUFFER> {
        let mut words = [0u64; size_of::<NTFS_VOLUME_DATA_BUFFER>().div_ceil(8) + 1];
        let n = self
            .ioctl::<()>(
                FSCTL_GET_NTFS_VOLUME_DATA,
                None,
                as_bytes_mut(&mut words),
                stop,
            )
            .ok()?;
        if n < size_of::<NTFS_VOLUME_DATA_BUFFER>() {
            return None;
        }
        // SAFETY: the buffer is 8-byte aligned, large enough, and the struct
        // is plain old data valid for any bit pattern.
        Some(unsafe { std::ptr::read(words.as_ptr().cast::<NTFS_VOLUME_DATA_BUFFER>()) })
    }

    /// Enumerate every MFT record into `ix`. `progress` receives the number
    /// of records read so far after every block (the caller throttles it).
    /// Returns how many records were unreadable and left out of `ix`.
    pub fn scan(
        &self,
        ix: &mut VolumeIndex,
        high_usn: i64,
        buf: &mut [u64],
        stop: &Event,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u32, IoError> {
        let mut req = MFT_ENUM_DATA_V0 {
            StartFileReferenceNumber: 0,
            LowUsn: 0,
            HighUsn: high_usn,
        };
        let mut name = String::new();
        let mut done = 0u64;
        let mut dropped = 0u32;
        loop {
            let bytes = as_bytes_mut(buf);
            let n = match self.ioctl(FSCTL_ENUM_USN_DATA, Some(&req), bytes, stop) {
                Ok(n) => n,
                Err(IoError::Win32(ERROR_HANDLE_EOF)) => return Ok(dropped),
                Err(e) => return Err(e),
            };
            // A reply without its 8-byte prefix is not a valid answer: stopping
            // here would pass a truncated listing off as a complete one.
            let Some(next) = usn::prefix_u64(&bytes[..n]) else {
                return Err(IoError::Win32(ERROR_INVALID_DATA));
            };
            let mut recs = usn::records(&bytes[8..n]);
            for rec in &mut recs {
                rec.name_into(&mut name);
                ix.upsert(rec.record, rec.parent, &name, rec.is_dir());
                done += 1;
            }
            dropped += recs.dropped();
            progress(done);
            if next == req.StartFileReferenceNumber {
                return Ok(dropped);
            }
            req.StartFileReferenceNumber = next;
        }
    }

    /// Journal records after `start_usn`. With `wait` the call blocks until
    /// some exist (or `stop`); without it, it returns at once with whatever
    /// is there (only the 8-byte next USN when nothing is).
    /// Returns the bytes written to `buf` (8-byte next USN + records).
    pub fn read_journal(
        &self,
        journal: &Journal,
        start_usn: i64,
        reasons: u32,
        wait: bool,
        buf: &mut [u64],
        stop: &Event,
    ) -> Result<usize, IoError> {
        let req = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: start_usn,
            ReasonMask: reasons,
            ReturnOnlyOnClose: 0,
            Timeout: 0,
            BytesToWaitFor: u64::from(wait),
            UsnJournalID: journal.id,
        };
        let code = FSCTL_READ_USN_JOURNAL;
        #[cfg(test)]
        let code = {
            JOURNAL_READS.set(JOURNAL_READS.get() + 1);
            if self.unprivileged {
                windows::Win32::System::Ioctl::FSCTL_READ_UNPRIVILEGED_USN_JOURNAL
            } else {
                code
            }
        };
        self.ioctl(code, Some(&req), as_bytes_mut(buf), stop)
    }
}
