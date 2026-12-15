//! Named-pipe line transport for the coordinator/front-end/worker
//! protocol (docs/前端协议.md). Overlapped I/O throughout so every wait
//! can carry a timeout and optionally watch a child process handle:
//! the coordinator must notice a front end that exits or never says
//! hello within 8 seconds, and a worker whose UAC prompt was refused.
//!
//! API signatures verified against the windows 0.58 crate sources.

#![cfg(windows)]

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, WAIT_EVENT, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    FILE_SHARE_MODE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForMultipleObjects, INFINITE};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_BROKEN_PIPE: u32 = 109;
const ERROR_PIPE_BUSY: u32 = 231;
const ERROR_PIPE_CONNECTED: u32 = 535;
const ERROR_IO_PENDING: u32 = 997;

#[derive(Debug)]
pub enum PipeError {
    Io(io::Error),
    Timeout,
    ChildExited,
}

impl std::fmt::Display for PipeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PipeError::Io(e) => write!(f, "pipe io error: {e}"),
            PipeError::Timeout => write!(f, "pipe wait timed out"),
            PipeError::ChildExited => write!(f, "child process exited"),
        }
    }
}

impl From<io::Error> for PipeError {
    fn from(e: io::Error) -> Self {
        PipeError::Io(e)
    }
}

pub type PipeResult<T> = Result<T, PipeError>;

fn wide(s: &str) -> Vec<u16> {
    OsString::from(s).encode_wide().chain([0]).collect()
}

fn last_error() -> io::Error {
    io::Error::from_raw_os_error(unsafe { GetLastError().0 as i32 })
}

/// windows-core errors from Win32 calls carry the Win32 code in the low
/// 16 bits of an HRESULT_FROM_WIN32 value.
fn win32_code(e: &windows::core::Error) -> u32 {
    (e.code().0 as u32) & 0xffff
}

enum WaitOutcome {
    Signaled,
    ChildExited,
    Timeout,
}

pub struct PipeConn {
    handle: HANDLE,
    event: HANDLE,
    /// Bytes read but not yet returned as a line.
    buf: Vec<u8>,
}

impl Drop for PipeConn {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
            let _ = CloseHandle(self.event);
        }
    }
}

impl PipeConn {
    fn from_handle(handle: HANDLE) -> io::Result<Self> {
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|e| io::Error::from_raw_os_error(win32_code(&e) as i32))?;
        Ok(PipeConn {
            handle,
            event,
            buf: Vec::new(),
        })
    }

    /// Create the server end. `FILE_FLAG_FIRST_PIPE_INSTANCE` makes a
    /// name collision (another process squatting our random name) fail
    /// loudly instead of silently joining someone else's pipe.
    pub fn create_server(name: &str) -> io::Result<Self> {
        let name_w = wide(name);
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(name_w.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                64 * 1024,
                64 * 1024,
                0,
                None,
            )
        };
        if handle.is_invalid() {
            return Err(last_error());
        }
        Self::from_handle(handle)
    }

    /// Connect as a client, retrying while the server pipe is busy or
    /// not created yet, until `timeout` elapses.
    pub fn connect_client(name: &str, timeout: Duration) -> io::Result<Self> {
        let name_w = wide(name);
        let deadline = Instant::now() + timeout;
        loop {
            let result = unsafe {
                CreateFileW(
                    PCWSTR(name_w.as_ptr()),
                    0x8000_0000 | 0x4000_0000, // GENERIC_READ | GENERIC_WRITE
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    None,
                )
            };
            match result {
                Ok(handle) => return Self::from_handle(handle),
                Err(e) => {
                    let code = win32_code(&e);
                    if Instant::now() >= deadline {
                        return Err(io::Error::from_raw_os_error(code as i32));
                    }
                    if code == ERROR_PIPE_BUSY {
                        unsafe {
                            let _ = WaitNamedPipeW(PCWSTR(name_w.as_ptr()), 1000);
                        }
                    } else if code == ERROR_FILE_NOT_FOUND {
                        std::thread::sleep(Duration::from_millis(100));
                    } else {
                        return Err(io::Error::from_raw_os_error(code as i32));
                    }
                }
            }
        }
    }

    fn overlapped(&self) -> OVERLAPPED {
        // Manual-reset event: clear the previous operation's signal
        // before issuing the next one, or the wait returns instantly
        // for an operation that has not completed yet.
        unsafe {
            let _ = windows::Win32::System::Threading::ResetEvent(self.event);
        }
        OVERLAPPED {
            hEvent: self.event,
            ..Default::default()
        }
    }

    /// Wait for the overlapped operation on `ov` to finish, watching an
    /// optional child process handle. On timeout/child-exit the pending
    /// operation is cancelled and reaped before returning, so the
    /// caller's buffers are safe to drop.
    fn wait_op(
        &self,
        ov: &OVERLAPPED,
        timeout: Option<Duration>,
        child: Option<HANDLE>,
    ) -> PipeResult<u32> {
        let ms = timeout
            .map(|d| d.as_millis().min(INFINITE as u128 - 1) as u32)
            .unwrap_or(INFINITE);
        let handles: Vec<HANDLE> = match child {
            Some(c) => vec![self.event, c],
            None => vec![self.event],
        };
        let wait: WAIT_EVENT = unsafe { WaitForMultipleObjects(&handles, false, ms) };
        let outcome = if wait == WAIT_OBJECT_0 {
            WaitOutcome::Signaled
        } else if child.is_some() && wait.0 == WAIT_OBJECT_0.0 + 1 {
            WaitOutcome::ChildExited
        } else if wait == WAIT_TIMEOUT {
            WaitOutcome::Timeout
        } else if wait == WAIT_FAILED {
            return Err(last_error().into());
        } else {
            return Err(
                io::Error::other(format!("WaitForMultipleObjects returned {}", wait.0)).into(),
            );
        };
        match outcome {
            WaitOutcome::Signaled => {
                let mut transferred: u32 = 0;
                unsafe { GetOverlappedResult(self.handle, ov, &mut transferred, false) }
                    .map_err(|e| io::Error::from_raw_os_error(win32_code(&e) as i32))?;
                Ok(transferred)
            }
            WaitOutcome::Timeout | WaitOutcome::ChildExited => {
                unsafe {
                    let _ = CancelIoEx(self.handle, Some(ov));
                    // Reap: wait for the cancellation to complete so the
                    // OVERLAPPED and buffers outlive the operation.
                    let mut transferred: u32 = 0;
                    let _ = GetOverlappedResult(self.handle, ov, &mut transferred, true);
                }
                Err(match outcome {
                    WaitOutcome::Timeout => PipeError::Timeout,
                    _ => PipeError::ChildExited,
                })
            }
        }
    }

    /// Wait for a client to connect (server end).
    pub fn wait_connect(&mut self, timeout: Duration, child: Option<HANDLE>) -> PipeResult<()> {
        let mut ov = self.overlapped();
        match unsafe { ConnectNamedPipe(self.handle, Some(&mut ov)) } {
            Ok(()) => Ok(()),
            Err(e) => match win32_code(&e) {
                ERROR_PIPE_CONNECTED => Ok(()),
                ERROR_IO_PENDING => {
                    self.wait_op(&ov, Some(timeout), child)?;
                    Ok(())
                }
                code => Err(io::Error::from_raw_os_error(code as i32).into()),
            },
        }
    }

    /// Read one `\n`-terminated line. `Ok(None)` is a clean EOF (peer
    /// closed the pipe). A final unterminated line is still returned.
    pub fn read_line(
        &mut self,
        timeout: Option<Duration>,
        child: Option<HANDLE>,
    ) -> PipeResult<Option<String>> {
        let deadline = timeout.map(|d| Instant::now() + d);
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
                line.pop(); // \n
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
            }
            let remaining = match deadline {
                Some(d) => Some(
                    d.checked_duration_since(Instant::now())
                        .ok_or(PipeError::Timeout)?,
                ),
                None => None,
            };
            let mut chunk = [0u8; 8192];
            let mut ov = self.overlapped();
            let read = unsafe { ReadFile(self.handle, Some(&mut chunk), None, Some(&mut ov)) };
            let n = match read {
                Ok(()) => {
                    let mut transferred: u32 = 0;
                    match unsafe { GetOverlappedResult(self.handle, &ov, &mut transferred, false) }
                    {
                        Ok(()) => transferred as usize,
                        Err(e) if win32_code(&e) == ERROR_BROKEN_PIPE => 0,
                        Err(e) => {
                            return Err(io::Error::from_raw_os_error(win32_code(&e) as i32).into())
                        }
                    }
                }
                Err(e) => match win32_code(&e) {
                    ERROR_IO_PENDING => self.wait_op(&ov, remaining, child)? as usize,
                    ERROR_BROKEN_PIPE => 0,
                    code => return Err(io::Error::from_raw_os_error(code as i32).into()),
                },
            };
            if n == 0 {
                // EOF: hand back any partial line, then report closure.
                if self.buf.is_empty() {
                    return Ok(None);
                }
                let line = std::mem::take(&mut self.buf);
                return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    /// Write one JSON line (the `\n` is added here).
    pub fn write_line(&mut self, line: &str) -> PipeResult<()> {
        let mut bytes = line.as_bytes().to_vec();
        bytes.push(b'\n');
        let mut sent = 0usize;
        while sent < bytes.len() {
            let mut ov = self.overlapped();
            let write =
                unsafe { WriteFile(self.handle, Some(&bytes[sent..]), None, Some(&mut ov)) };
            let n = match write {
                Ok(()) => {
                    let mut transferred: u32 = 0;
                    unsafe { GetOverlappedResult(self.handle, &ov, &mut transferred, false) }
                        .map_err(|e| io::Error::from_raw_os_error(win32_code(&e) as i32))?;
                    transferred as usize
                }
                Err(e) if win32_code(&e) == ERROR_IO_PENDING => {
                    self.wait_op(&ov, None, None)? as usize
                }
                Err(e) => return Err(io::Error::from_raw_os_error(win32_code(&e) as i32).into()),
            };
            if n == 0 {
                return Err(
                    io::Error::new(io::ErrorKind::WriteZero, "pipe write returned 0").into(),
                );
            }
            sent += n;
        }
        Ok(())
    }

    pub fn disconnect(&self) {
        unsafe {
            let _ = DisconnectNamedPipe(self.handle);
        }
    }
}
