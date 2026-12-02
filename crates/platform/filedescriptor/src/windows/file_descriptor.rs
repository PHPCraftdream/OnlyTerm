use crate::{AsRawSocketDescriptor, Error, FileDescriptor, OwnedHandle, Result};
use std::io::{self, Error as IoError};
use std::os::windows::prelude::*;
use std::ptr;
use winapi::um::fileapi::*;
use winapi::um::winsock2::{ioctlsocket, recv, send, SOCKET};

impl FileDescriptor {
    /// Take over a handle that something else owns and gives up: a `File`,
    /// the pipe of a child process, or the standard library's own
    /// `OwnedHandle`. See `OwnedHandle::new`.
    pub fn new<F: Into<std::os::windows::io::OwnedHandle>>(f: F) -> Self {
        Self {
            handle: OwnedHandle::new(f),
        }
    }

    /// Whether this is a socket, and not a pipe, a file or a console.
    pub fn is_socket(&self) -> bool {
        self.handle.is_socket_handle()
    }

    /// The socket this is, or `None` if it is something else. `AsSocket` says
    /// that it is a socket without being able to check; this does.
    pub fn try_as_socket(&self) -> Option<BorrowedSocket<'_>> {
        if !self.is_socket() {
            return None;
        }
        // SAFETY: it is a socket, as was just checked, and it is borrowed for
        // the lifetime of `self`, which owns it.
        Some(unsafe { BorrowedSocket::borrow_raw(self.handle.as_raw_handle() as RawSocket) })
    }

    #[inline]
    pub(crate) fn as_stdio_impl(&self) -> Result<std::process::Stdio> {
        let duped = self.handle.try_clone()?;
        let handle = duped.into_raw_handle();
        // SAFETY: `handle` is a duplicated, valid HANDLE obtained via
        // DuplicateHandle; ownership is transferred to `Stdio`.
        let stdio = unsafe { std::process::Stdio::from_raw_handle(handle) };
        Ok(stdio)
    }

    #[inline]
    pub(crate) fn set_non_blocking_impl(&mut self, non_blocking: bool) -> Result<()> {
        if !self.handle.is_socket_handle() {
            return Err(Error::OnlySocketsNonBlocking);
        }

        let mut on = if non_blocking { 1 } else { 0 };
        // SAFETY: The handle was verified to be a socket; FIONBIO is a
        // standard ioctl.
        let res = unsafe {
            ioctlsocket(
                self.as_raw_socket() as SOCKET,
                winapi::um::winsock2::FIONBIO,
                &mut on,
            )
        };
        if res != 0 {
            Err(Error::FionBio(std::io::Error::last_os_error()))
        } else {
            Ok(())
        }
    }
}

impl IntoRawHandle for FileDescriptor {
    fn into_raw_handle(self) -> RawHandle {
        self.handle.into_raw_handle()
    }
}

impl AsRawHandle for FileDescriptor {
    fn as_raw_handle(&self) -> RawHandle {
        self.handle.as_raw_handle()
    }
}

impl FromRawHandle for FileDescriptor {
    // SAFETY: forwarded from the trait contract — the caller guarantees
    // `handle` is a valid, owned HANDLE.
    unsafe fn from_raw_handle(handle: RawHandle) -> FileDescriptor {
        Self {
            handle: OwnedHandle::from_raw_handle(handle),
        }
    }
}

impl IntoRawSocket for FileDescriptor {
    fn into_raw_socket(self) -> RawSocket {
        // FIXME: this isn't a guaranteed conversion!
        debug_assert!(self.handle.is_socket_handle());
        self.handle.into_raw_handle() as RawSocket
    }
}

impl AsRawSocket for FileDescriptor {
    fn as_raw_socket(&self) -> RawSocket {
        // FIXME: this isn't a guaranteed conversion!
        debug_assert!(self.handle.is_socket_handle());
        self.handle.as_raw_handle() as RawSocket
    }
}

impl AsSocket for FileDescriptor {
    fn as_socket(&self) -> BorrowedSocket<'_> {
        // SAFETY: `self.as_raw_socket()` returns a valid socket handle; the
        // `BorrowedSocket` borrows it for the lifetime of `self`.
        unsafe { BorrowedSocket::borrow_raw(self.as_raw_socket()) }
    }
}

impl FromRawSocket for FileDescriptor {
    // SAFETY: forwarded from the trait contract — the caller guarantees
    // `handle` is a valid, owned socket.
    unsafe fn from_raw_socket(handle: RawSocket) -> FileDescriptor {
        Self {
            handle: OwnedHandle::from_raw_handle(handle as RawHandle),
        }
    }
}

impl io::Read for FileDescriptor {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.handle.is_socket_handle() {
            // It's important to use the winsock functions to read/write
            // even though ReadFile and WriteFile technically work; only
            // the winsock functions respect non-blocking mode.
            // SAFETY: `self.as_socket_descriptor()` is a valid socket;
            // `buf.as_mut_ptr()` is a valid buffer of `buf.len()` bytes.
            let num_read = unsafe {
                recv(
                    self.as_socket_descriptor(),
                    buf.as_mut_ptr() as *mut _,
                    buf.len() as _,
                    0,
                )
            };
            if num_read < 0 {
                Err(IoError::last_os_error())
            } else {
                Ok(num_read as usize)
            }
        } else {
            let mut num_read = 0;
            // SAFETY: `self.handle.as_raw_handle()` is a valid file handle;
            // `buf.as_mut_ptr()` and `&mut num_read` are valid out-pointers.
            let ok = unsafe {
                ReadFile(
                    self.handle.as_raw_handle() as *mut _,
                    buf.as_mut_ptr() as *mut _,
                    buf.len() as _,
                    &mut num_read,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                let err = IoError::last_os_error();
                if err.kind() == std::io::ErrorKind::BrokenPipe {
                    Ok(0)
                } else {
                    Err(err)
                }
            } else {
                Ok(num_read as usize)
            }
        }
    }
}

impl io::Write for &FileDescriptor {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.handle.is_socket_handle() {
            // SAFETY: `self.as_socket_descriptor()` is a valid socket;
            // `buf.as_ptr()` is a valid buffer of `buf.len()` bytes.
            let num_wrote = unsafe {
                send(
                    self.as_socket_descriptor(),
                    buf.as_ptr() as *const _,
                    buf.len() as _,
                    0,
                )
            };
            if num_wrote < 0 {
                Err(IoError::last_os_error())
            } else {
                Ok(num_wrote as usize)
            }
        } else {
            let mut num_wrote = 0;
            // SAFETY: `self.handle.as_raw_handle()` is a valid file handle;
            // `buf.as_ptr()` and `&mut num_wrote` are valid.
            let ok = unsafe {
                WriteFile(
                    self.handle.as_raw_handle() as *mut _,
                    buf.as_ptr() as *const _,
                    buf.len() as u32,
                    &mut num_wrote,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                Err(IoError::last_os_error())
            } else {
                Ok(num_wrote as usize)
            }
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl io::Write for FileDescriptor {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (&*self).write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&*self).flush()
    }
}
