//! A font file that is mapped into memory and cannot be changed by anyone else
//! while it is.
//!
//! The parser reads the mapped bytes as a `&[u8]`, which is only sound if the
//! bytes do not change under it. A map alone does not give that: the OS shows
//! the file's contents, whoever writes them. What does is the file being held
//! open without write (and delete) sharing for as long as the map lives: another
//! process cannot open the file for writing, and a file that someone already has
//! open for writing is not mapped at all (the caller reads it instead).
//!
//! The bytes are not copied. A copy of every font would keep a few hundred
//! megabytes of system fonts in memory for the life of the process, while a map
//! only holds the pages that were touched.

use std::fs::File;
use std::io;
use std::ops::Deref;
use std::path::Path;

/// The bytes of a font file, backed by a map of the file.
pub(crate) struct MappedFile {
    // Declared first, so the view is unmapped before the file is released.
    map: memmap2::Mmap,
    _lock: File,
}

impl MappedFile {
    /// Maps `path`, or says why it cannot be done safely. An error is not a
    /// failure of the file: the caller reads the file instead.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let file = open_without_write_sharing(path)?;
        // SAFETY: `file` is open without `FILE_SHARE_WRITE` and
        // `FILE_SHARE_DELETE`, and it is kept in `_lock` for as long as the
        // map lives. While it is, no other process can open the file for
        // writing, and a file that was already open for writing is refused
        // above, so the mapped bytes do not change.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        Ok(Self { map, _lock: file })
    }
}

impl Deref for MappedFile {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.map
    }
}

#[cfg(windows)]
fn open_without_write_sharing(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_SHARE_READ only.
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
}

/// Other systems have no way to keep a file from being written, so nothing is
/// mapped there.
#[cfg(not(windows))]
fn open_without_write_sharing(_path: &Path) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    /// A file in the temporary folder that is removed when the value is dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn with_contents(tag: &str, contents: &[u8]) -> Self {
            let path = std::env::temp_dir().join(format!(
                "onlyterm-mapped-file-{}-{tag}.bin",
                std::process::id()
            ));
            std::fs::write(&path, contents).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    const ERROR_SHARING_VIOLATION: i32 = 32;

    #[test]
    fn it_gives_the_bytes_of_the_file() {
        let file = Scratch::with_contents("bytes", b"0123456789");
        let mapped = MappedFile::open(&file.0).unwrap();
        assert_eq!(&*mapped, b"0123456789");
    }

    /// The point of holding the file: nobody else can write to it, or delete
    /// it, under the parser.
    #[test]
    fn nobody_else_can_write_to_or_delete_a_mapped_file() {
        let file = Scratch::with_contents("held", b"abcdef");
        let mapped = MappedFile::open(&file.0).unwrap();

        let write = std::fs::OpenOptions::new().write(true).open(&file.0);
        assert_eq!(
            write.unwrap_err().raw_os_error(),
            Some(ERROR_SHARING_VIOLATION)
        );
        let append = std::fs::OpenOptions::new().append(true).open(&file.0);
        assert!(append.is_err());
        assert!(std::fs::remove_file(&file.0).is_err());
        assert!(std::fs::write(&file.0, b"changed").is_err());

        assert_eq!(&*mapped, b"abcdef", "the bytes are as they were");
    }

    #[test]
    fn a_mapped_file_can_still_be_read_by_others() {
        let file = Scratch::with_contents("shared-read", b"abcdef");
        let _mapped = MappedFile::open(&file.0).unwrap();
        assert_eq!(std::fs::read(&file.0).unwrap(), b"abcdef");
        let second = MappedFile::open(&file.0).unwrap();
        assert_eq!(&*second, b"abcdef");
    }

    #[test]
    fn the_file_is_released_with_the_map() {
        let file = Scratch::with_contents("released", b"abcdef");
        drop(MappedFile::open(&file.0).unwrap());
        let mut write = std::fs::OpenOptions::new()
            .write(true)
            .open(&file.0)
            .unwrap();
        write.write_all(b"X").unwrap();
    }

    /// A file that someone has open for writing may change at any moment: it
    /// is not mapped, so that the caller reads it instead.
    #[test]
    fn a_file_that_is_open_for_writing_is_not_mapped() {
        let file = Scratch::with_contents("writer", b"abcdef");
        let _writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&file.0)
            .unwrap();
        let err = MappedFile::open(&file.0).err().expect("must not be mapped");
        assert_eq!(err.raw_os_error(), Some(ERROR_SHARING_VIOLATION));
    }

    fn a_real_font(tag: &str) -> Scratch {
        let font = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..")
            .join("assets/fonts/JetBrainsMono-Regular.ttf");
        Scratch::with_contents(tag, &std::fs::read(font).unwrap())
    }

    fn enumerate(path: &Path) -> Vec<crate::parser::ParsedFont> {
        use crate::locator::{FontDataSource, FontOrigin};
        let mut found = vec![];
        crate::parser::parse_and_collect_font_info(
            &FontDataSource::OnDisk(path.to_path_buf()),
            &mut found,
            FontOrigin::FontDirs,
        )
        .unwrap();
        found
    }

    /// A font that someone is writing to cannot be mapped, and must still be
    /// found: it is read instead.
    #[test]
    fn a_font_that_is_open_for_writing_is_still_enumerated() {
        let font = a_real_font("enumerate-writer");
        let _writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&font.0)
            .unwrap();

        assert_eq!(enumerate(&font.0).len(), 1);
    }

    /// The fonts that are enumerated keep their files from being changed for as
    /// long as they live, and let go of them after.
    #[test]
    fn an_enumerated_font_holds_its_file_until_it_is_dropped() {
        let font = a_real_font("enumerate-held");
        let found = enumerate(&font.0);
        assert_eq!(found.len(), 1);

        let write = std::fs::OpenOptions::new().write(true).open(&font.0);
        assert_eq!(
            write.unwrap_err().raw_os_error(),
            Some(ERROR_SHARING_VIOLATION)
        );

        drop(found);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&font.0)
            .expect("the file is released with the fonts");
    }

    #[test]
    fn a_file_that_is_not_there_is_an_error() {
        let path = std::env::temp_dir().join("onlyterm-mapped-file-no-such-file.bin");
        assert!(MappedFile::open(&path).is_err());
    }
}
