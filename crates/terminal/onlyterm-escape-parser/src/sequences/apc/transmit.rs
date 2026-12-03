use crate::allocate::*;
use crate::osc::{base64_decode, base64_encode};
use core::fmt::Formatter;

pub(super) fn get<'a>(keys: &BTreeMap<&str, &'a str>, k: &str) -> Option<&'a str> {
    keys.get(k).copied()
}

pub(super) fn geti<T: core::str::FromStr>(keys: &BTreeMap<&str, &str>, k: &str) -> Option<T> {
    get(keys, k).and_then(|s| s.parse().ok())
}

pub(super) fn set<T: ToString>(
    keys: &mut BTreeMap<&'static str, String>,
    k: &'static str,
    v: &Option<T>,
) {
    if let Some(v) = v {
        keys.insert(k, v.to_string());
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum KittyImageData {
    /// The data bytes, baes64-encoded fragments.
    /// t='d'
    Direct(String),
    DirectBin(Vec<u8>),
    /// The path to a file containing the data.
    /// t='f'
    File {
        path: String,
        /// the amount of data to read.
        /// S=...
        data_size: Option<u32>,
        /// The offset at which to read.
        /// O=...
        data_offset: Option<u32>,
    },
    /// The path to a temporary file containing the data.
    /// If the path is in a known temporary location,
    /// it should be removed once the data has been read
    /// t='t'
    TemporaryFile {
        path: String,
        /// the amount of data to read.
        /// S=...
        data_size: Option<u32>,
        /// The offset at which to read.
        /// O=...
        data_offset: Option<u32>,
    },

    /// The name of a shared memory object.
    /// Can be opened via shm_open() and then should be removed
    /// via shm_unlink().
    /// On Windows, OpenFileMapping(), MapViewOfFile(), UnmapViewOfFile()
    /// and CloseHandle() are used to access and release the data.
    /// t='s'
    SharedMem {
        name: String,
        /// the amount of data to read.
        /// S=...
        data_size: Option<u32>,
        /// The offset at which to read.
        /// O=...
        data_offset: Option<u32>,
    },
}

impl core::fmt::Debug for KittyImageData {
    fn fmt(&self, fmt: &mut Formatter) -> core::fmt::Result {
        match self {
            Self::Direct(data) => write!(fmt, "Direct({} bytes of data)", data.len()),
            Self::DirectBin(data) => write!(fmt, "DirectBin({} bytes of data)", data.len()),
            Self::File {
                path,
                data_offset,
                data_size,
            } => fmt
                .debug_struct("File")
                .field("path", &path)
                .field("data_offset", &data_offset)
                .field("data_size", data_size)
                .finish(),
            Self::TemporaryFile {
                path,
                data_offset,
                data_size,
            } => fmt
                .debug_struct("TemporaryFile")
                .field("path", &path)
                .field("data_offset", &data_offset)
                .field("data_size", data_size)
                .finish(),
            Self::SharedMem {
                name,
                data_offset,
                data_size,
            } => fmt
                .debug_struct("SharedMem")
                .field("name", &name)
                .field("data_offset", &data_offset)
                .field("data_size", data_size)
                .finish(),
        }
    }
}

impl KittyImageData {
    pub(super) fn from_keys(keys: &BTreeMap<&str, &str>, payload: &[u8]) -> Option<Self> {
        let t = get(keys, "t").unwrap_or("d");

        match t {
            "d" => Some(Self::Direct(String::from_utf8(payload.to_vec()).ok()?)),
            "f" => Some(Self::File {
                path: String::from_utf8(base64_decode(payload).ok()?).ok()?,
                data_size: geti(keys, "S"),
                data_offset: geti(keys, "O"),
            }),
            "t" => Some(Self::TemporaryFile {
                path: String::from_utf8(base64_decode(payload).ok()?).ok()?,
                data_size: geti(keys, "S"),
                data_offset: geti(keys, "O"),
            }),
            "s" => Some(Self::SharedMem {
                name: String::from_utf8(base64_decode(payload).ok()?).ok()?,
                data_size: geti(keys, "S"),
                data_offset: geti(keys, "O"),
            }),
            _ => None,
        }
    }

    pub(super) fn to_keys(&self, keys: &mut BTreeMap<&'static str, String>) {
        match self {
            Self::Direct(d) => {
                keys.insert("payload", d.to_string());
            }
            Self::DirectBin(d) => {
                keys.insert("payload", base64_encode(d));
            }
            Self::File {
                path,
                data_offset,
                data_size,
            } => {
                keys.insert("t", "f".to_string());
                keys.insert("payload", base64_encode(path));
                set(keys, "S", data_size);
                set(keys, "S", data_offset);
            }
            Self::TemporaryFile {
                path,
                data_offset,
                data_size,
            } => {
                keys.insert("t", "t".to_string());
                keys.insert("payload", base64_encode(path));
                set(keys, "S", data_size);
                set(keys, "S", data_offset);
            }
            Self::SharedMem {
                name,
                data_offset,
                data_size,
            } => {
                keys.insert("t", "s".to_string());
                keys.insert("payload", base64_encode(name));
                set(keys, "S", data_size);
                set(keys, "S", data_offset);
            }
        }
    }

    /// Take the image data bytes.
    /// This operation is not repeatable as some of the sources require
    /// removing the underlying file or shared memory object as part
    /// of the read operaiton.
    #[cfg(feature = "kitty-shm")]
    pub fn load_data(self) -> std::io::Result<Vec<u8>> {
        match self {
            Self::Direct(data) => base64_decode(data).map_err(|err| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("base64 decode: {err:#}"),
                )
            }),
            Self::DirectBin(bin) => Ok(bin),
            Self::File {
                path,
                data_offset,
                data_size,
            } => read_from_file(&path, data_offset, data_size, MAX_FILE_TRANSMISSION),
            Self::TemporaryFile {
                path,
                data_offset,
                data_size,
            } => {
                let data = read_from_file(&path, data_offset, data_size, MAX_FILE_TRANSMISSION)?;
                // Deleting is only for a file the protocol itself made in a
                // temporary directory; the check is on the file, not on its name
                // as a string.
                if may_delete_temporary_file(std::path::Path::new(&path), &temporary_dirs()) {
                    if let Err(err) = std::fs::remove_file(&path) {
                        log::error!(
                            "Unable to remove kitty image protocol temporary file {}: {:#}",
                            path,
                            err
                        );
                    }
                } else {
                    log::warn!(
                        "kitty image protocol temporary file {} isn't a protocol file in a \
                                temporary directory; won't try to remove it",
                        path
                    );
                }

                Ok(data)
            }
            Self::SharedMem {
                name,
                data_offset,
                data_size,
            } => read_shared_memory_data(&name, data_offset, data_size),
        }
    }
}

/// The most one transmission may read from a file or from shared memory: the
/// terminal's image budget is of that size, and more could not be kept anyway.
#[cfg(feature = "kitty-shm")]
const MAX_FILE_TRANSMISSION: u64 = 256 * 1024 * 1024;

/// Refuses a read of more than a transmission may carry. This is asked before
/// anything is allocated for the data.
#[cfg(feature = "kitty-shm")]
fn check_transmission_len(len: u64) -> std::io::Result<()> {
    if len > MAX_FILE_TRANSMISSION {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{len} bytes are more than the {MAX_FILE_TRANSMISSION} \
                 that one transmission may carry"
            ),
        ));
    }
    Ok(())
}

/// The path that a program in the terminal (or on the far end of an ssh
/// connection) asked to have read. It has to be a plain local path: a network
/// path (`\\host\share`) is not opened at all, because opening it is already
/// something that happens on the user's behalf towards another machine, and a
/// device path is not a file.
#[cfg(feature = "kitty-shm")]
fn trusted_local_path(path: &str) -> std::io::Result<std::path::PathBuf> {
    use std::io::{Error, ErrorKind};
    let path = std::path::Path::new(path);
    if !path.is_absolute() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "the path of an image file must be absolute",
        ));
    }
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next()
        && !matches!(prefix.kind(), std::path::Prefix::Disk(_))
    {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "network and device paths are not read as image files",
        ));
    }
    Ok(path.to_path_buf())
}

/// Reads at most `limit` bytes of the regular file at `path`, starting at
/// `data_offset`: `data_size` of them, or to the end of the file. The path is
/// checked before it is opened, the opened object before it is read, and the size
/// before anything is allocated for it.
#[cfg(feature = "kitty-shm")]
fn read_from_file(
    path: &str,
    data_offset: Option<u32>,
    data_size: Option<u32>,
    limit: u64,
) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind, Read, Seek};
    let mut f = std::fs::File::open(trusted_local_path(path)?)?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "not a regular file; refusing to read it as an image",
        ));
    }
    let offset = data_offset.map_or(0, u64::from);
    let wanted = data_size
        .map(u64::from)
        .unwrap_or_else(|| meta.len().saturating_sub(offset));
    if wanted > limit {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("{wanted} bytes of image data is more than the {limit} allowed"),
        ));
    }
    f.seek(std::io::SeekFrom::Start(offset))?;
    let mut data = vec![];
    f.take(wanted).read_to_end(&mut data)?;
    if data_size.is_some() && (data.len() as u64) < wanted {
        return Err(Error::from(ErrorKind::UnexpectedEof));
    }
    Ok(data)
}

/// Directories whose protocol temporary files may be deleted after a read.
#[cfg(feature = "kitty-shm")]
fn temporary_dirs() -> Vec<std::path::PathBuf> {
    #[cfg(unix)]
    {
        let mut dirs = vec![std::env::temp_dir()];
        dirs.extend(["/tmp", "/var/tmp", "/dev/shm"].map(std::path::PathBuf::from));
        dirs
    }
    #[cfg(not(unix))]
    {
        vec![std::env::temp_dir()]
    }
}

/// Whether `path` is a file that the graphics protocol may have left in one of
/// `temp_dirs`: the protocol puts `tty-graphics-protocol` in the name of such a
/// file, and what is compared is the real location of the file (links and `..`
/// resolved), by path components: `C:\Temporary` is not inside `C:\Temp`.
#[cfg(feature = "kitty-shm")]
fn may_delete_temporary_file(path: &std::path::Path, temp_dirs: &[std::path::PathBuf]) -> bool {
    let named_by_protocol = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.contains("tty-graphics-protocol"));
    if !named_by_protocol {
        return false;
    }
    let Ok(real) = path.canonicalize() else {
        return false;
    };
    temp_dirs.iter().any(|dir| {
        dir.canonicalize()
            .is_ok_and(|dir| real.starts_with(&dir) && real != dir)
    })
}

#[cfg(all(feature = "kitty-shm", unix, not(target_os = "android")))]
fn read_shared_memory_data(
    name: &str,
    data_offset: Option<u32>,
    data_size: Option<u32>,
) -> std::result::Result<std::vec::Vec<u8>, std::io::Error> {
    use nix::sys::mman::{shm_open, shm_unlink};
    use std::fs::File;
    use std::io::{Read, Seek};

    let fd = shm_open(
        name,
        nix::fcntl::OFlag::O_RDONLY,
        nix::sys::stat::Mode::empty(),
    )
    .map_err(|_| {
        let err = std::io::Error::last_os_error();
        std::io::Error::new(
            std::io::ErrorKind::Other,
            format!("shm_open {} failed: {:#}", name, err),
        )
    })?;
    let mut f = File::from(fd);
    if let Some(offset) = data_offset {
        f.seek(std::io::SeekFrom::Start(offset.into()))?;
    }
    let data = if let Some(len) = data_size {
        check_transmission_len(len.into())?;
        let mut res = vec![0u8; len as usize];
        f.read_exact(&mut res)?;
        res
    } else {
        let mut res = vec![];
        f.by_ref()
            .take(MAX_FILE_TRANSMISSION + 1)
            .read_to_end(&mut res)?;
        check_transmission_len(res.len() as u64)?;
        res
    };

    if let Err(err) = shm_unlink(name) {
        log::warn!(
            "Unable to unlink kitty image protocol shm file {}: {:#}",
            name,
            err
        );
    }
    Ok(data)
}

#[cfg(all(feature = "kitty-shm", unix, target_os = "android"))]
fn read_shared_memory_data(
    _name: &str,
    _data_offset: Option<u32>,
    _data_size: Option<u32>,
) -> std::result::Result<std::vec::Vec<u8>, std::io::Error> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(all(feature = "kitty-shm", windows))]
mod win {
    use winapi::um::handleapi::CloseHandle;
    use winapi::um::memoryapi::{
        FILE_MAP_READ, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery,
    };
    use winapi::um::winnt::{HANDLE, MEMORY_BASIC_INFORMATION};

    struct HandleWrapper {
        handle: HANDLE,
    }

    struct SharedMemObject {
        _handle: HandleWrapper,
        buf: *mut u8,
    }

    impl Drop for HandleWrapper {
        fn drop(&mut self) {
            // SAFETY: `handle` was returned by `OpenFileMappingW` and is owned
            // exclusively by this wrapper, so it is closed exactly once here.
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }

    impl Drop for SharedMemObject {
        fn drop(&mut self) {
            // SAFETY: `buf` was returned by the matching `MapViewOfFile` call
            // and is owned exclusively by this struct, so it is unmapped
            // exactly once here, before `_handle` closes the mapping object.
            unsafe {
                UnmapViewOfFile(self.buf as _);
            }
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

    pub fn read_shared_memory_data(
        name: &str,
        data_offset: Option<u32>,
        data_size: Option<u32>,
    ) -> std::result::Result<std::vec::Vec<u8>, std::io::Error> {
        let wide_name = wide_string(name);

        // Read access only: the image is read, never written, and the sender
        // is another process.
        //
        // SAFETY: `wide_name` is a valid null-terminated UTF-16 string owned
        // by this function for the duration of the call; failure is reported
        // via a null return and handled below, not through UB.
        let handle = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide_name.as_ptr()) };
        if handle.is_null() {
            let err = std::io::Error::last_os_error();
            return Err(std::io::Error::other(format!(
                "OpenFileMappingW {} failed: {:#}",
                name, err
            )));
        }

        let handle_wrapper = HandleWrapper { handle };
        // SAFETY: `handle_wrapper.handle` was just verified non-null above,
        // so it is a valid file-mapping handle; mapping the whole object
        // (size 0) is a plain FFI call, failure reported via null return.
        let buf = unsafe { MapViewOfFile(handle_wrapper.handle, FILE_MAP_READ, 0, 0, 0) };
        if buf.is_null() {
            let err = std::io::Error::last_os_error();
            return Err(std::io::Error::other(format!(
                "MapViewOfFile failed: {:#}",
                err
            )));
        }

        let shm = SharedMemObject {
            _handle: handle_wrapper,
            buf: buf as *mut u8,
        };

        let mut memory_info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: `shm.buf` is a valid pointer into the view mapped above and
        // is not dereferenced here (VirtualQuery only inspects the address
        // range); `memory_info` is a live, correctly-sized out-parameter
        // matching `MEMORY_BASIC_INFORMATION`'s layout.
        let res = unsafe {
            VirtualQuery(
                shm.buf as _,
                &mut memory_info as *mut MEMORY_BASIC_INFORMATION,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if res == 0 {
            let err = std::io::Error::last_os_error();
            return Err(std::io::Error::other(format!(
                "Can't get the size of Shared Memory, VirtualQuery failed: {:#}",
                err
            )));
        }
        let mut size = memory_info.RegionSize;
        let offset = data_offset.unwrap_or(0) as usize;
        if offset >= size {
            return Err(std::io::Error::other(format!(
                "offset {} bigger than or equal to shm region size {}",
                offset, size
            )));
        }
        size = size.saturating_sub(offset);
        if let Some(val) = data_size {
            size = size.min(val as usize);
        }
        // The whole object may be far larger than what is asked for; what is
        // copied is checked before the copy is made.
        super::check_transmission_len(size as u64)?;
        // The sender may write to the object while it is copied, so it is
        // copied through the raw pointer: a `&[u8]` over memory that changes
        // under it is undefined behaviour, whatever is done with it.
        let mut data = Vec::<u8>::with_capacity(size);
        // SAFETY: `offset < size` was checked above and `size` was clamped to
        // the region reported by `VirtualQuery`, so `[buf+offset, buf+offset+size)`
        // lies entirely within the mapped view; `shm` is still alive (dropped
        // only after this function returns), keeping the mapping valid. `data`
        // has room for `size` bytes and does not overlap the view.
        unsafe {
            std::ptr::copy_nonoverlapping(shm.buf.add(offset), data.as_mut_ptr(), size);
            data.set_len(size);
        }

        Ok(data)
    }
}

#[cfg(all(feature = "kitty-shm", windows))]
use win::read_shared_memory_data;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum KittyImageVerbosity {
    Verbose,
    OnlyErrors,
    Quiet,
}

impl KittyImageVerbosity {
    pub(super) fn from_keys(keys: &BTreeMap<&str, &str>) -> Option<Self> {
        match get(keys, "q") {
            None | Some("0") => Some(Self::Verbose),
            Some("1") => Some(Self::OnlyErrors),
            Some("2") => Some(Self::Quiet),
            _ => None,
        }
    }

    pub(super) fn to_keys(self, keys: &mut BTreeMap<&'static str, String>) {
        match self {
            Self::Verbose => {}
            Self::OnlyErrors => {
                keys.insert("q", "1".to_string());
            }
            Self::Quiet => {
                keys.insert("q", "2".to_string());
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KittyImageFormat {
    /// f=24
    Rgb,
    /// f=32
    Rgba,
    /// f=100
    Png,
}

impl KittyImageFormat {
    pub(super) fn from_keys(keys: &BTreeMap<&str, &str>) -> Option<Option<Self>> {
        match get(keys, "f") {
            None => Some(None),
            Some("32") => Some(Some(Self::Rgba)),
            Some("24") => Some(Some(Self::Rgb)),
            Some("100") => Some(Some(Self::Png)),
            _ => None,
        }
    }

    pub(super) fn to_keys(&self, keys: &mut BTreeMap<&'static str, String>) {
        match self {
            Self::Rgb => keys.insert("f", "24".to_string()),
            Self::Rgba => keys.insert("f", "32".to_string()),
            Self::Png => keys.insert("f", "100".to_string()),
        };
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KittyImageCompression {
    None,
    /// o='z'
    Deflate,
}

impl KittyImageCompression {
    pub(super) fn from_keys(keys: &BTreeMap<&str, &str>) -> Option<Self> {
        match get(keys, "o") {
            None => Some(Self::None),
            Some("z") => Some(Self::Deflate),
            _ => None,
        }
    }

    pub(super) fn to_keys(&self, keys: &mut BTreeMap<&'static str, String>) {
        match self {
            Self::None => {}
            Self::Deflate => {
                keys.insert("o", "z".to_string());
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyImageTransmit {
    /// f=...
    pub format: Option<KittyImageFormat>,
    /// combination of t=... and d=...
    pub data: KittyImageData,
    /// s=...
    pub width: Option<u32>,
    /// v=...
    pub height: Option<u32>,
    /// The image id.
    /// i=...
    pub image_id: Option<u32>,
    /// The image number
    /// I=...
    pub image_number: Option<u32>,
    /// o=...
    pub compression: KittyImageCompression,

    /// m=0 or m=1
    pub more_data_follows: bool,
}

impl KittyImageTransmit {
    pub(super) fn from_keys(keys: &BTreeMap<&str, &str>, payload: &[u8]) -> Option<Self> {
        Some(Self {
            format: KittyImageFormat::from_keys(keys)?,
            data: KittyImageData::from_keys(keys, payload)?,
            compression: KittyImageCompression::from_keys(keys)?,
            width: geti(keys, "s"),
            height: geti(keys, "v"),
            image_id: geti(keys, "i"),
            image_number: geti(keys, "I"),
            more_data_follows: match get(keys, "m") {
                None | Some("0") => false,
                Some("1") => true,
                _ => return None,
            },
        })
    }

    pub(super) fn to_keys(&self, keys: &mut BTreeMap<&'static str, String>) {
        if let Some(f) = &self.format {
            f.to_keys(keys);
        }

        set(keys, "s", &self.width);
        set(keys, "v", &self.height);
        set(keys, "i", &self.image_id);
        set(keys, "I", &self.image_number);
        if self.more_data_follows {
            keys.insert("m", "1".to_string());
        }

        self.compression.to_keys(keys);
        self.data.to_keys(keys);
    }
}

#[cfg(all(test, feature = "kitty-shm"))]
mod kitty_file_tests {
    use super::*;
    use std::io::ErrorKind;

    fn write(dir: &std::path::Path, name: &str, data: &[u8]) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, data).unwrap();
        path
    }

    fn text(path: &std::path::Path) -> String {
        path.to_str().unwrap().to_string()
    }

    #[test]
    fn a_plain_file_is_read_whole_or_in_part() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "a.bin", b"0123456789");
        let path = text(&path);
        assert_eq!(
            read_from_file(&path, None, None, 100).unwrap(),
            b"0123456789"
        );
        assert_eq!(
            read_from_file(&path, Some(2), None, 100).unwrap(),
            b"23456789"
        );
        assert_eq!(
            read_from_file(&path, Some(2), Some(3), 100).unwrap(),
            b"234"
        );
        assert_eq!(read_from_file(&path, Some(20), None, 100).unwrap(), b"");
    }

    #[test]
    fn a_transmission_is_limited_before_anything_is_allocated() {
        assert!(check_transmission_len(0).is_ok());
        assert!(check_transmission_len(MAX_FILE_TRANSMISSION).is_ok());
        let err = check_transmission_len(MAX_FILE_TRANSMISSION + 1).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        // A size that a u32 can carry is as large as 4 GiB.
        assert!(check_transmission_len(u64::from(u32::MAX)).is_err());
    }

    #[test]
    fn a_shared_memory_object_that_is_not_there_is_an_error_not_a_huge_allocation() {
        // The size asked for is far beyond the limit and nothing is there.
        let err = read_shared_memory_data("onlyterm-test-no-such-object", None, Some(u32::MAX))
            .unwrap_err();
        assert!(!err.to_string().is_empty());
    }

    #[test]
    fn a_size_past_the_end_of_the_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = text(&write(dir.path(), "a.bin", b"0123"));
        let err = read_from_file(&path, None, Some(10), 100).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
    }

    #[test]
    fn more_than_the_limit_is_refused_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = text(&write(dir.path(), "a.bin", &[7u8; 64]));
        let err = read_from_file(&path, None, None, 10).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        // The size the sender asks for counts as well, not just the file size: a
        // few bytes of file must not make room for gigabytes.
        let err = read_from_file(&path, None, Some(u32::MAX), 1 << 20).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
    }

    #[test]
    fn a_directory_is_not_an_image() {
        let dir = tempfile::tempdir().unwrap();
        let err = read_from_file(&text(dir.path()), None, None, 100).unwrap_err();
        assert!(
            matches!(
                err.kind(),
                ErrorKind::InvalidInput | ErrorKind::PermissionDenied
            ),
            "{err:?}"
        );
    }

    #[test]
    fn a_relative_path_is_refused() {
        let err = trusted_local_path("image.png").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
    }

    /// A named shared memory object like the one a sender makes, for as long
    /// as the value lives.
    #[cfg(windows)]
    struct SharedMemory {
        name: String,
        handle: winapi::um::winnt::HANDLE,
    }

    #[cfg(windows)]
    impl SharedMemory {
        fn with_contents(tag: &str, contents: &[u8]) -> Self {
            use winapi::um::handleapi::INVALID_HANDLE_VALUE;
            use winapi::um::memoryapi::{
                CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
            };
            use winapi::um::winnt::PAGE_READWRITE;

            let name = format!("onlyterm-test-shm-{}-{tag}", std::process::id());
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: `wide` is a null-terminated UTF-16 name that outlives the call.
            let handle = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    std::ptr::null_mut(),
                    PAGE_READWRITE,
                    0,
                    contents.len() as u32,
                    wide.as_ptr(),
                )
            };
            assert!(!handle.is_null(), "CreateFileMappingW failed");
            // SAFETY: `handle` is the mapping that was just created, of
            // `contents.len()` bytes, and the view is unmapped right after the copy.
            unsafe {
                let view = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, contents.len());
                assert!(!view.is_null(), "MapViewOfFile failed");
                std::ptr::copy_nonoverlapping(contents.as_ptr(), view as *mut u8, contents.len());
                UnmapViewOfFile(view);
            }
            Self { name, handle }
        }
    }

    #[cfg(windows)]
    impl Drop for SharedMemory {
        fn drop(&mut self) {
            // SAFETY: `handle` was returned by `CreateFileMappingW` and is closed once.
            unsafe {
                winapi::um::handleapi::CloseHandle(self.handle);
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_shared_memory_object_is_copied_whole_or_in_part() {
        let object = SharedMemory::with_contents("copy", b"0123456789");
        assert_eq!(
            read_shared_memory_data(&object.name, Some(2), Some(3)).unwrap(),
            b"234"
        );
        assert_eq!(
            read_shared_memory_data(&object.name, None, Some(10)).unwrap(),
            b"0123456789"
        );
        // Without a size the whole region is copied: it is as long as its pages.
        let whole = read_shared_memory_data(&object.name, Some(8), None).unwrap();
        assert_eq!(&whole[..2], b"89");
        assert!(whole[2..].iter().all(|&byte| byte == 0));
    }

    #[cfg(windows)]
    #[test]
    fn an_offset_past_a_shared_memory_object_is_an_error() {
        let object = SharedMemory::with_contents("offset", b"0123456789");
        let err = read_shared_memory_data(&object.name, Some(1 << 20), Some(1)).unwrap_err();
        assert!(err.to_string().contains("offset"), "{err}");
    }

    /// Opening `\\host\share\x` makes this machine log on to `host`: it must not
    /// be something that the output of a terminal can cause.
    #[cfg(windows)]
    #[test]
    fn network_and_device_paths_are_not_opened() {
        for path in [
            r"\\attacker\share\a.png",
            r"\\attacker@SSL\share\a.png",
            r"\\?\UNC\attacker\share\a.png",
            r"\\.\pipe\something",
            r"\\.\COM1",
        ] {
            let err = trusted_local_path(path).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::PermissionDenied, "{path}");
            assert!(read_from_file(path, None, None, 100).is_err(), "{path}");
        }
        assert!(trusted_local_path(r"C:\Users\someone\a.png").is_ok());
    }

    #[test]
    fn only_a_protocol_file_inside_a_temp_dir_may_be_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let temp_dirs = [temp.path().to_path_buf()];

        let ours = write(temp.path(), "x-tty-graphics-protocol-1", b"x");
        assert!(may_delete_temporary_file(&ours, &temp_dirs));

        // Right name, wrong place.
        let outside = write(elsewhere.path(), "x-tty-graphics-protocol-1", b"x");
        assert!(!may_delete_temporary_file(&outside, &temp_dirs));

        // Right place, not a protocol file.
        let other = write(temp.path(), "document.txt", b"x");
        assert!(!may_delete_temporary_file(&other, &temp_dirs));

        // A path that only starts out inside the temp dir.
        std::fs::create_dir(temp.path().join("sub")).unwrap();
        let escaping = temp
            .path()
            .join("sub")
            .join("..")
            .join("..")
            .join(elsewhere.path().file_name().unwrap())
            .join("x-tty-graphics-protocol-1");
        assert!(!may_delete_temporary_file(&escaping, &temp_dirs));

        // A file that does not exist is not deleted.
        assert!(!may_delete_temporary_file(
            &temp.path().join("x-tty-graphics-protocol-2"),
            &temp_dirs
        ));
        // Nor is the temp dir itself.
        assert!(!may_delete_temporary_file(temp.path(), &temp_dirs));
    }

    /// The sibling whose name only begins like the temp dir is not inside it.
    #[test]
    fn a_directory_that_only_shares_the_start_of_the_name_is_not_inside() {
        let parent = tempfile::tempdir().unwrap();
        let temp = parent.path().join("Temp");
        let lookalike = parent.path().join("Temporary");
        std::fs::create_dir(&temp).unwrap();
        std::fs::create_dir(&lookalike).unwrap();
        let file = write(&lookalike, "x-tty-graphics-protocol-1", b"x");
        assert!(!may_delete_temporary_file(&file, &[temp]));
    }

    #[test]
    fn a_temporary_file_is_read_and_removed_only_when_it_may_be() {
        // Under the real temp dir: the one place load_data deletes from.
        let marked = tempfile::Builder::new()
            .prefix("onlyterm-test-tty-graphics-protocol-")
            .tempfile()
            .unwrap();
        std::fs::write(marked.path(), b"image").unwrap();
        let (_, marked_path) = marked.keep().unwrap();
        let data = KittyImageData::TemporaryFile {
            path: text(&marked_path),
            data_offset: None,
            data_size: None,
        }
        .load_data()
        .unwrap();
        assert_eq!(data, b"image");
        assert!(
            !marked_path.exists(),
            "the protocol's temporary file is removed"
        );

        let plain = tempfile::Builder::new()
            .prefix("onlyterm-test-keep-")
            .tempfile()
            .unwrap();
        std::fs::write(plain.path(), b"image").unwrap();
        let (_, plain_path) = plain.keep().unwrap();
        let data = KittyImageData::TemporaryFile {
            path: text(&plain_path),
            data_offset: None,
            data_size: None,
        }
        .load_data()
        .unwrap();
        assert_eq!(data, b"image");
        assert!(
            plain_path.exists(),
            "a file that is not the protocol's stays"
        );
        std::fs::remove_file(plain_path).unwrap();
    }
}
