use anyhow::Context;
use onlyterm_uds::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// There's a lot more code in this windows module than I thought I would need
/// to write.  Ostensibly, we could get away with making a symlink by taking
/// the SessionName environment variable, combining it with the class name
/// and using a symlink to point to the actual path.
/// Symlinks are problematic on Windows, and the SessionName environment
/// variable may not be set.
/// It's a bit of a chore to resolve the name, and then it would be more
/// of a chore to manage the symlink.
/// What this module does is logically equivalent to the above, except
/// that it creates a piece of shared memory in the per-desktop namespace.
/// While there is a lot of code in here, it is simpler overall because
/// the naming is managed by the OS, as well as automatically removing
/// the name from the namespace when there are no more references to it.
#[cfg(windows)]
mod windows {
    use super::*;
    use std::io::Error as IoError;
    use winapi::um::handleapi::{CloseHandle, INVALID_HANDLE_VALUE};
    use winapi::um::memoryapi::{
        CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    };
    use winapi::um::synchapi::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
    use winapi::um::winbase::{INFINITE, WAIT_ABANDONED, WAIT_OBJECT_0};
    use winapi::um::winnt::{HANDLE, PAGE_READWRITE};

    const MAX_NAME: usize = 1024;

    /// Keeps the published name alive for the duration of the process.
    pub struct NameHolder {
        _mapping: FileMapping,
        _view: MappedView,
    }

    /// A Windows file mapping
    struct FileMapping {
        name: String,
        handle: HANDLE,
        size: usize,
    }

    impl Drop for FileMapping {
        fn drop(&mut self) {
            // SAFETY: `self.handle` is an owned HANDLE obtained from
            // CreateFileMappingW/OpenFileMappingW and not closed elsewhere; the
            // type ensures single ownership, so closing it once on drop is sound.
            unsafe { CloseHandle(self.handle) };
        }
    }

    impl FileMapping {
        /// Create a new or open an existing mapping with the specified name/size
        pub fn create(name: &str, size: usize) -> anyhow::Result<Self> {
            let wide_name = wide_string(name);

            // SAFETY: `INVALID_HANDLE_VALUE` backed by the page file is a valid
            // mapping source; the security attrs pointer is null (default). The
            // size and name args are well-formed; `wide_name` is NUL-terminated
            // (see `wide_string`) and outlives the call.
            let handle = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    std::ptr::null_mut(),
                    PAGE_READWRITE,
                    0,
                    size as _,
                    wide_name.as_ptr(),
                )
            };
            if handle.is_null() {
                return Err(IoError::last_os_error())
                    .with_context(|| format!("creating shared memory with name {}", name));
            }
            Ok(Self {
                name: name.to_string(),
                handle,
                size,
            })
        }

        /// Attempt to open an existing mapping
        pub fn open(name: &str, size: usize) -> anyhow::Result<Self> {
            let wide_name = wide_string(name);

            // SAFETY: `wide_name` is NUL-terminated (see `wide_string`) and
            // outlives the call; the access/inherit args are constants.
            let handle = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, wide_name.as_ptr()) };
            if handle.is_null() {
                return Err(IoError::last_os_error())
                    .with_context(|| format!("creating shared memory with name {}", name));
            }
            Ok(Self {
                name: name.to_string(),
                handle,
                size,
            })
        }

        /// Map the mapping into the process address space
        pub fn map(&self) -> anyhow::Result<MappedView> {
            // SAFETY: `self.handle` is a valid file-mapping HANDLE; the offset
            // is 0 and `self.size` matches the size the mapping was created with.
            let buf =
                unsafe { MapViewOfFile(self.handle, FILE_MAP_ALL_ACCESS, 0, 0, self.size as _) };
            if buf.is_null() {
                return Err(IoError::last_os_error()).with_context(|| {
                    format!("mapping view of shared memory with name {}", self.name)
                });
            }
            Ok(MappedView {
                buf: buf as _,
                size: self.size,
            })
        }
    }

    /// A mutex that can be used to coordinate between processes
    struct NamedMutex {
        handle: HANDLE,
    }
    impl Drop for NamedMutex {
        fn drop(&mut self) {
            // SAFETY: `self.handle` is an owned mutex HANDLE from CreateMutexW,
            // closed exactly once on drop.
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }

    impl NamedMutex {
        /// Create a mutex with the specified name
        pub fn new(name: &str) -> anyhow::Result<Self> {
            let wide_name = wide_string(name);
            // SAFETY: null security attrs and an initial-owner arg of 0 are
            // valid; `wide_name` is NUL-terminated (see `wide_string`) and
            // outlives the call.
            let handle = unsafe { CreateMutexW(std::ptr::null_mut(), 0, wide_name.as_ptr()) };
            if handle.is_null() {
                return Err(IoError::last_os_error())
                    .with_context(|| format!("creating mutex name {}", name));
            }
            Ok(Self { handle })
        }

        /// Acquire the mutex, and perform `func` while the mutex is held.
        /// Once `func` returns, the mutex is released.
        /// Returns the result of `func`.
        pub fn with_lock<F, T>(&self, func: F) -> anyhow::Result<T>
        where
            F: FnOnce() -> anyhow::Result<T>,
        {
            // SAFETY: `self.handle` is a valid sync-object HANDLE; the call
            // blocks until signaled without touching caller memory.
            let res = unsafe { WaitForSingleObject(self.handle, INFINITE) };
            match res {
                WAIT_OBJECT_0 => {}
                // The previous owner ended without releasing the mutex. The
                // mutex is ours all the same, and has to be released; what it
                // guarded may be half written, which the caller checks as it
                // reads it.
                WAIT_ABANDONED => {
                    log::warn!("the mutex of the published sockets was abandoned by its owner");
                }
                _ => return Err(IoError::last_os_error()).context("acquire mutex"),
            }

            // Released when this goes, whether `func` returns or panics.
            let _held = HeldMutex(self.handle);
            func()
        }
    }

    /// A mutex that this thread holds, released when it goes.
    struct HeldMutex(HANDLE);

    impl Drop for HeldMutex {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid mutex HANDLE that this thread owns:
            // it was acquired with WaitForSingleObject (a result of either
            // WAIT_OBJECT_0 or WAIT_ABANDONED makes the caller the owner).
            unsafe { ReleaseMutex(self.0) };
        }
    }

    #[cfg(test)]
    mod mutex_tests {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Instant;

        static NEXT: AtomicUsize = AtomicUsize::new(0);

        fn unique_name() -> String {
            format!(
                "Local\\onlyterm-test-mutex-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            )
        }

        #[test]
        fn a_mutex_abandoned_by_its_owner_is_acquired_and_released() {
            let name = unique_name();
            // A thread takes the mutex and ends without releasing it.
            let owner = {
                let name = name.clone();
                std::thread::spawn(move || {
                    let mutex = NamedMutex::new(&name).unwrap();
                    // SAFETY: the handle is the valid mutex handle just made.
                    let res = unsafe { WaitForSingleObject(mutex.handle, INFINITE) };
                    assert_eq!(res, WAIT_OBJECT_0);
                    // Dropping the handle does not release a mutex that is held.
                })
            };
            owner.join().unwrap();

            let mutex = NamedMutex::new(&name).unwrap();
            assert_eq!(mutex.with_lock(|| Ok(42)).unwrap(), 42);

            // And it was released: another thread can take it.
            let other = {
                let name = name.clone();
                std::thread::spawn(move || {
                    NamedMutex::new(&name).unwrap().with_lock(|| Ok(7)).unwrap()
                })
            };
            let deadline = Instant::now() + Duration::from_secs(20);
            while !other.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(other.is_finished(), "the mutex was not released");
            assert_eq!(other.join().unwrap(), 7);
        }

        #[test]
        fn a_panic_while_the_mutex_is_held_releases_it() {
            let name = unique_name();
            let mutex = NamedMutex::new(&name).unwrap();

            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = mutex.with_lock::<_, ()>(|| panic!("the callback panics"));
            }));
            assert!(result.is_err());

            // This thread still lives, and a mutex it owned would stay owned
            // by it: another thread must be able to take it.
            let other = {
                let name = name.clone();
                std::thread::spawn(move || {
                    NamedMutex::new(&name).unwrap().with_lock(|| Ok(1)).unwrap()
                })
            };
            let deadline = Instant::now() + Duration::from_secs(20);
            while !other.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                other.is_finished(),
                "the mutex was not released by the panic"
            );
            assert_eq!(other.join().unwrap(), 1);
        }
    }

    /// A materialized view of a mapping
    struct MappedView {
        buf: *mut u8,
        size: usize,
    }

    impl Drop for MappedView {
        fn drop(&mut self) {
            // SAFETY: `self.buf` is a valid base address returned by
            // MapViewOfFile and owned solely by this MappedView, so unmapping
            // once on drop is sound.
            unsafe {
                UnmapViewOfFile(self.buf as _);
            }
        }
    }

    impl MappedView {
        fn slice_mut(&mut self) -> &mut [u8] {
            // SAFETY: `self.buf` is a valid, mapped, `self.size`-byte region from
            // MapViewOfFile; the borrow ties the slice to `&mut self` so no aliasing.
            unsafe { std::slice::from_raw_parts_mut(self.buf, self.size) }
        }

        fn slice(&self) -> &[u8] {
            // SAFETY: `self.buf` is a valid, mapped, `self.size`-byte region from
            // MapViewOfFile; the borrow ties the slice to `&self`.
            unsafe { std::slice::from_raw_parts(self.buf, self.size) }
        }
    }

    impl NameHolder {
        /// Computes the names of the objects; they use Local scoped
        /// names so that we have one per desktop, rather than one
        /// system wide.
        fn compute_names(class_name: &str) -> (String, String) {
            let mutex_name = format!("Local\\onlyterm-sock-mutex-{}", class_name);
            let map_name = format!("Local\\onlyterm-sock-{}", class_name);
            (mutex_name, map_name)
        }

        /// Publish path as the path for class_name.
        pub fn new(path: &Path, class_name: &str) -> anyhow::Result<Self> {
            let (mutex_name, map_name) = Self::compute_names(class_name);
            // Publish the full path rather than just the file name.
            // Unix domain socket connect() on Windows resolves relative
            // paths against the cwd of the *connecting* process, so a
            // published bare file name like `gui-sock-1234` is only
            // connectable when the client happens to have its cwd set
            // to the runtime dir. Publishing the absolute path makes
            // `onlyterm cli` work from any shell/cwd.
            let path = path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("path is not UTF8!"))?
                .to_string();
            anyhow::ensure!(
                path.len() < MAX_NAME,
                "socket path {} is too long to publish",
                path
            );

            let mutex = NamedMutex::new(&mutex_name)?;
            mutex.with_lock(|| {
                let mapping = FileMapping::create(&map_name, MAX_NAME)?;
                let mut view = mapping.map()?;

                let target_slice = view.slice_mut();
                let len = path.len();

                target_slice[0..len].copy_from_slice(path.as_bytes());
                target_slice[len] = 0;

                log::debug!("published gui path as {}", path);

                Ok(Self {
                    _mapping: mapping,
                    _view: view,
                })
            })
        }

        /// Resolve the existing path for class_name
        pub fn resolve(class_name: &str) -> anyhow::Result<PathBuf> {
            let (mutex_name, map_name) = Self::compute_names(class_name);
            let mutex = NamedMutex::new(&mutex_name)?;
            mutex.with_lock(|| {
                let mapping = FileMapping::open(&map_name, MAX_NAME)?;
                let view = mapping.map()?;

                let source_slice = view.slice();
                let len = source_slice
                    .iter()
                    .position(|&c| c == 0)
                    .ok_or_else(|| anyhow::anyhow!("shared memory is not NUL terminated!"))?;

                let path = std::str::from_utf8(&source_slice[0..len])
                    .context("reading path from shared memory")?;

                let path: PathBuf = path.into();

                // Compatibility: older GUI instances published just the
                // socket file name rather than the full path. Anchor such
                // relative names to the runtime dir so that connecting
                // works regardless of our current directory.
                let path = resolve_relative_to_runtime(path);

                Ok(path)
            })
        }
    }

    /// Anchor a possibly-relative published socket name to the runtime dir.
    /// Newer GUI instances publish the full absolute path (returned as-is);
    /// older instances published only the file name, which must be joined
    /// with `RUNTIME_DIR` to be connectable regardless of our cwd.
    fn resolve_relative_to_runtime(path: PathBuf) -> PathBuf {
        if path.is_absolute() {
            path
        } else {
            onlyterm_config::RUNTIME_DIR.join(path)
        }
    }

    /// Convert a rust string to a windows wide string
    fn wide_string(s: &str) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A new() then resolve() round-trip must yield the *full* published
        /// path unchanged (the fix publishes the whole path, not just file_name).
        #[test]
        fn roundtrip_publishes_full_path() {
            let class_name = format!("up15-rt-{}", std::process::id());
            let path = std::env::temp_dir().join(format!("gui-sock-test{}", std::process::id()));
            assert!(
                path.is_absolute(),
                "temp_dir must be absolute for this test to be meaningful"
            );

            let holder = NameHolder::new(&path, &class_name).expect("NameHolder::new");
            let resolved = NameHolder::resolve(&class_name).expect("NameHolder::resolve");

            assert_eq!(
                resolved, path,
                "resolve must return the full published path"
            );
            drop(holder);
        }

        /// An absolute published path must be returned verbatim.
        #[test]
        fn absolute_name_is_not_reanchored() {
            let abs = PathBuf::from(r"C:\some\runtime\dir\gui-sock-1234");
            let resolved = resolve_relative_to_runtime(abs.clone());
            assert_eq!(resolved, abs);
        }

        /// A bare file name (the old GUI format) must be anchored under
        /// RUNTIME_DIR so it is connectable from any cwd.
        #[test]
        fn relative_name_is_anchored_to_runtime_dir() {
            let rel = PathBuf::from("gui-sock-1234");
            let anchored = resolve_relative_to_runtime(rel);

            assert!(anchored.is_absolute(), "anchored path must be absolute");
            assert_eq!(
                anchored.file_name().and_then(|s| s.to_str()),
                Some("gui-sock-1234"),
                "file name must be preserved"
            );
            assert!(
                anchored.starts_with(&*onlyterm_config::RUNTIME_DIR),
                "relative name must be joined under RUNTIME_DIR, got {}",
                anchored.display()
            );
        }
    }
}

pub use self::windows::NameHolder;

/// Unconditionally update the published path to match the provided path,
/// even if there is a running instance with a legitimate published path.
pub fn publish_gui_sock_path(path: &Path, class_name: &str) -> anyhow::Result<NameHolder> {
    NameHolder::new(path, class_name)
}

/// Resolve the last published path for `class_name`.
/// If successful, there is NO guarantee that the returned path references
/// a running instance; it is just the last published path.
pub fn resolve_gui_sock_path(class_name: &str) -> anyhow::Result<PathBuf> {
    NameHolder::resolve(class_name)
}

/// This function returns a list of the gui-sock- paths in
/// the runtime dir.  These represent the locally running
/// instances of onlyterm-gui.
/// The list is pruned of any entries that are not live
/// and then sorted with the eldest instance first.
pub fn discover_gui_socks() -> Vec<PathBuf> {
    let mut socks = vec![];

    #[derive(Debug)]
    struct Entry {
        path: PathBuf,
        age: Duration,
    }

    /// Get an idea of the age of the entry.
    /// Some filesystems don't support reporting `created`,
    /// so fall back on `modified`.
    fn meta_age(meta: &std::fs::Metadata) -> Duration {
        let t = if let Ok(created) = meta.created() {
            created
        } else if let Ok(changed) = meta.modified() {
            changed
        } else {
            return Duration::from_millis(300);
        };
        if let Ok(d) = SystemTime::now().duration_since(t) {
            d
        } else {
            Duration::from_millis(300)
        }
    }

    if let Ok(dir) = std::fs::read_dir(&*onlyterm_config::RUNTIME_DIR) {
        for entry in dir.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if name.starts_with("gui-sock-") {
                    let path = entry.path();
                    if let Ok(meta) = entry.metadata() {
                        let age = meta_age(&meta);
                        if is_sock_dead(&path) && age > Duration::from_secs(1) {
                            let _ = std::fs::remove_file(&path);
                        } else {
                            socks.push(Entry { path, age });
                        }
                    }
                }
            }
        }
    }

    socks.sort_by(|a, b| a.age.cmp(&b.age).reverse());
    log::trace!("{:?}", socks);
    socks.into_iter().map(|e| e.path).collect()
}

fn is_sock_dead(sock: &std::path::Path) -> bool {
    UnixStream::connect(sock).is_err()
}
