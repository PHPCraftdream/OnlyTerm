use super::*;
use std::io::Write;
use std::marker::PhantomData;
use std::os::windows::io::{AsRawHandle, IntoRawHandle, RawHandle};
use std::sync::{Mutex, MutexGuard};
use winapi::um::handleapi::GetHandleInformation;

/// Some tests look at a handle value after it was closed, so no other test may
/// open a handle in between.
static HANDLES: Mutex<()> = Mutex::new(());

fn exclusive() -> MutexGuard<'static, ()> {
    HANDLES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn open_nul() -> std::fs::File {
    std::fs::OpenOptions::new()
        .write(true)
        .open("NUL")
        .expect("the NUL device opens")
}

fn is_open(handle: RawHandle) -> bool {
    let mut flags = 0;
    // SAFETY: `GetHandleInformation` only looks the handle value up and writes
    // to `flags`; it reports an error for a value that is not an open handle.
    unsafe { GetHandleInformation(handle as _, &mut flags) != 0 }
}

#[test]
fn a_file_is_taken_over_and_closed_once() {
    let _exclusive = exclusive();
    let file = open_nul();
    let raw = file.as_raw_handle();

    let mut descriptor = FileDescriptor::new(file);

    assert_eq!(
        descriptor.as_raw_handle(),
        raw,
        "the same handle, not a copy"
    );
    assert!(is_open(raw));
    assert_eq!(descriptor.write(b"abc").expect("NUL takes a write"), 3);
    drop(descriptor);
    assert!(!is_open(raw), "closed together with the descriptor");
}

#[test]
fn the_standard_owned_handle_is_taken_over_and_closed_once() {
    let _exclusive = exclusive();
    let owned: std::os::windows::io::OwnedHandle = open_nul().into();
    let raw = owned.as_raw_handle();

    let handle = OwnedHandle::new(owned);

    assert_eq!(handle.as_raw_handle(), raw);
    assert!(is_open(raw));
    drop(handle);
    assert!(!is_open(raw), "closed together with the handle");
}

#[test]
fn the_kind_of_the_handle_is_probed() {
    let _exclusive = exclusive();
    let handle = OwnedHandle::new(open_nul());
    assert_eq!(handle.handle_type, HandleType::Char);
}

#[test]
fn a_dup_has_a_life_of_its_own() {
    let _exclusive = exclusive();
    let descriptor = FileDescriptor::new(open_nul());
    let raw = descriptor.as_raw_handle();
    let copy = descriptor.try_clone().expect("the handle duplicates");

    assert_ne!(copy.as_raw_handle(), raw);
    drop(descriptor);
    assert!(!is_open(raw));
    assert!(
        is_open(copy.as_raw_handle()),
        "the copy outlives the source"
    );
}

/// A type that only promises `IntoRawHandle`, which says nothing about who
/// owns the handle it returns.
struct Borrowed(RawHandle);

impl IntoRawHandle for Borrowed {
    fn into_raw_handle(self) -> RawHandle {
        self.0
    }
}

/// Tells at compile time whether `T` converts into the standard library's
/// `OwnedHandle`, the bound of `FileDescriptor::new`: the method call below
/// picks `Accepted` where the bound holds and falls back to `Refused`.
struct Probe<T>(PhantomData<T>);

trait Accepted {
    fn accepted(&self) -> bool {
        true
    }
}

impl<T: Into<std::os::windows::io::OwnedHandle>> Accepted for Probe<T> {}

trait Refused {
    fn accepted(&self) -> bool {
        false
    }
}

impl<T> Refused for &Probe<T> {}

macro_rules! accepted {
    ($t:ty) => {
        (&Probe::<$t>(PhantomData)).accepted()
    };
}

/// Checks that `new` takes what the probe accepts.
#[allow(dead_code)]
fn new_takes_whatever_converts<F: Into<std::os::windows::io::OwnedHandle>>(f: F) -> FileDescriptor {
    FileDescriptor::new(f)
}

#[test]
fn only_types_that_own_their_handle_are_accepted() {
    assert!(accepted!(std::fs::File));
    assert!(accepted!(std::os::windows::io::OwnedHandle));
    assert!(accepted!(std::process::ChildStdin));
    assert!(accepted!(std::process::ChildStdout));
    assert!(accepted!(std::process::ChildStderr));

    assert!(!accepted!(Borrowed), "IntoRawHandle alone is not ownership");
    assert!(!accepted!(RawHandle), "a bare HANDLE is not ownership");
}

#[test]
fn a_socket_is_asked_a_socket_and_a_file_is_not() {
    let (a, _b) = crate::socketpair().unwrap();
    assert!(a.is_socket());
    assert!(a.try_as_socket().is_some());

    let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
    let file = FileDescriptor::new(file);
    assert!(!file.is_socket());
    assert!(file.try_as_socket().is_none());
}

#[test]
fn a_pipe_is_not_a_socket() {
    let pipe = crate::Pipe::new().unwrap();
    assert!(!pipe.read.is_socket());
    assert!(!pipe.write.is_socket());
    assert!(pipe.read.try_as_socket().is_none());
}
