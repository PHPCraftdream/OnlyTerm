#![cfg(feature = "simple_tempdir")]

use crate::{BlobStorage, BoxedReader, BufSeekRead, ContentId, Error, LeaseId};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

type Refs = Arc<Mutex<HashMap<ContentId, usize>>>;

pub struct SimpleTempDir {
    root: TempDir,
    refs: Refs,
}

/// Gives back one reference to the content, and removes its file when it was
/// the last. A reader does this with the references of the store it was made
/// by, which is not necessarily the one that is registered by the time it goes.
fn release(refs: &Mutex<HashMap<ContentId, usize>>, root: &Path, content_id: ContentId) {
    let mut refs = refs.lock().unwrap();
    match refs.get_mut(&content_id) {
        Some(count) if *count > 1 => {
            *count -= 1;
        }
        Some(_) => {
            // The last reference: the file goes, and so does the entry, so
            // that the table holds what is stored and nothing else.
            refs.remove(&content_id);
            let path = root.join(format!("{content_id}"));
            if let Err(err) = std::fs::remove_file(&path) {
                eprintln!("Failed to remove {}: {err:#}", path.display());
            }
        }
        None => {
            // Shouldn't really happen...
        }
    }
}

impl SimpleTempDir {
    pub fn new() -> Result<Self, Error> {
        let root = tempfile::Builder::new()
            .prefix("onlyterm-blob-lease-")
            .rand_bytes(8)
            .tempdir()?;
        Ok(Self {
            root,
            refs: Refs::default(),
        })
    }

    pub fn new_in<P: AsRef<Path>>(path: P) -> Result<Self, Error> {
        let path = path.as_ref();
        std::fs::create_dir_all(path)?;
        let root = tempfile::Builder::new()
            .prefix("onlyterm-blob-lease-")
            .rand_bytes(8)
            .tempdir_in(path)?;
        Ok(Self {
            root,
            refs: Refs::default(),
        })
    }

    fn path_for_content(&self, content_id: ContentId) -> Result<PathBuf, Error> {
        let path = self.root.path().join(format!("{content_id}"));
        std::fs::create_dir_all(path.parent().unwrap())
            .map_err(|err| Error::StorageDirIoError(path.clone(), err))?;
        Ok(path)
    }

    fn add_ref(&self, content_id: ContentId) {
        *self.refs.lock().unwrap().entry(content_id).or_insert(0) += 1;
    }

    fn del_ref(&self, content_id: ContentId) {
        release(&self.refs, self.root.path(), content_id);
    }
}

impl BlobStorage for SimpleTempDir {
    fn store(&self, content_id: ContentId, data: &[u8], _lease_id: LeaseId) -> Result<(), Error> {
        let mut refs = self.refs.lock().unwrap();

        // A live reference means that this content-addressed file is already
        // stored, so reuse it rather than trying to replace it.
        if let Some(count) = refs.get_mut(&content_id) {
            if *count > 0 {
                *count += 1;
                return Ok(());
            }
        }

        let path = self.path_for_content(content_id)?;
        let mut file = tempfile::Builder::new()
            .prefix("new-")
            .rand_bytes(5)
            .tempfile_in(self.root.path())?;

        file.write_all(data)?;
        file.persist(&path)
            .map_err(|persist_err| persist_err.error)?;

        *refs.entry(content_id).or_insert(0) += 1;

        Ok(())
    }

    fn lease_by_content(&self, content_id: ContentId, _lease_id: LeaseId) -> Result<(), Error> {
        // Hold the same lock while checking the path and incrementing the
        // reference count. This serializes the check with `del_ref`, which
        // may remove the file when the last lease is dropped. Do not call
        // `add_ref` here: it acquires this mutex again and deadlocks.
        let mut refs = self.refs.lock().unwrap();
        let path = self.path_for_content(content_id)?;
        if path.exists() {
            *refs.entry(content_id).or_insert(0) += 1;
            Ok(())
        } else {
            Err(Error::ContentNotFound(content_id))
        }
    }

    fn get_data(&self, content_id: ContentId, _lease_id: LeaseId) -> Result<Vec<u8>, Error> {
        let _refs = self.refs.lock().unwrap();

        let path = self.path_for_content(content_id)?;
        std::fs::read(&path).map_err(|err| Error::StorageDirIoError(path, err))
    }

    fn get_reader(&self, content_id: ContentId, _lease_id: LeaseId) -> Result<BoxedReader, Error> {
        struct Reader {
            file: BufReader<File>,
            content_id: ContentId,
            refs: Refs,
            root: PathBuf,
        }

        impl BufSeekRead for Reader {}

        impl std::io::BufRead for Reader {
            fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
                self.file.fill_buf()
            }
            fn consume(&mut self, amount: usize) {
                self.file.consume(amount)
            }
        }

        impl std::io::Read for Reader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.file.read(buf)
            }
        }

        impl std::io::Seek for Reader {
            fn seek(&mut self, whence: std::io::SeekFrom) -> std::io::Result<u64> {
                self.file.seek(whence)
            }
        }

        impl Drop for Reader {
            fn drop(&mut self) {
                release(&self.refs, &self.root, self.content_id);
            }
        }

        let path = self.path_for_content(content_id)?;
        let file = BufReader::new(std::fs::File::open(&path)?);
        self.add_ref(content_id);

        Ok(Box::new(Reader {
            file,
            content_id,
            refs: Arc::clone(&self.refs),
            root: self.root.path().to_path_buf(),
        }))
    }

    fn advise_lease_dropped(&self, _lease_id: LeaseId, content_id: ContentId) -> Result<(), Error> {
        self.del_ref(content_id);
        Ok(())
    }

    fn advise_of_pid(&self, _pid: u32) -> Result<(), Error> {
        Ok(())
    }

    fn advise_pid_terminated(&self, _pid: u32) -> Result<(), Error> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storing_identical_content_reuses_existing_blob() {
        let storage = SimpleTempDir::new().unwrap();
        let data = b"shared animated image data";
        let content_id = ContentId::for_bytes(data);
        let first_lease = LeaseId::new();
        let second_lease = LeaseId::new();
        let reader_lease = LeaseId::new();

        storage.store(content_id, data, first_lease).unwrap();

        // Keeping this reader open reproduces Windows' access-denied error when
        // store tries to replace the existing content-addressed file.
        let reader = storage.get_reader(content_id, reader_lease).unwrap();
        storage
            .store(content_id, data, second_lease)
            .expect("storing identical content should reuse the existing blob");

        let stored = storage.get_data(content_id, first_lease).unwrap();
        assert_eq!(stored.as_slice(), data);
        assert_eq!(storage.refs.lock().unwrap().get(&content_id), Some(&3));

        let path = storage.path_for_content(content_id).unwrap();
        // The reader gives its reference back to this storage by itself.
        drop(reader);
        assert_eq!(storage.refs.lock().unwrap().get(&content_id), Some(&2));
        storage
            .advise_lease_dropped(first_lease, content_id)
            .unwrap();
        assert!(path.exists());

        storage
            .advise_lease_dropped(second_lease, content_id)
            .unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn dropping_the_store_removes_its_folder_with_what_is_in_it() {
        // `clear_storage` drops the registered store: this is what removes the
        // folder at exit.
        let parent = tempfile::tempdir().unwrap();
        let storage = SimpleTempDir::new_in(parent.path()).unwrap();
        let data = b"left behind";
        let id = ContentId::for_bytes(data);
        storage.store(id, data, LeaseId::new()).unwrap();
        let root = storage
            .path_for_content(id)
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        assert!(root.exists());

        drop(storage);

        assert!(!root.exists());
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_table_holds_nothing_for_content_that_is_gone() {
        let storage = SimpleTempDir::new().unwrap();
        let ids: Vec<_> = (0..20u8)
            .map(|n| {
                let data = [n; 16];
                let id = ContentId::for_bytes(&data);
                let lease = LeaseId::new();
                storage.store(id, &data, lease).unwrap();
                (id, lease)
            })
            .collect();
        assert_eq!(storage.refs.lock().unwrap().len(), 20);

        for (id, lease) in ids {
            storage.advise_lease_dropped(lease, id).unwrap();
        }

        assert!(storage.refs.lock().unwrap().is_empty());
    }

    #[test]
    fn content_can_be_stored_again_after_it_went() {
        let storage = SimpleTempDir::new().unwrap();
        let data = b"again";
        let id = ContentId::for_bytes(data);
        let lease = LeaseId::new();

        storage.store(id, data, lease).unwrap();
        storage.advise_lease_dropped(lease, id).unwrap();
        assert!(!storage.path_for_content(id).unwrap().exists());

        storage.store(id, data, LeaseId::new()).unwrap();
        assert_eq!(
            storage.get_data(id, LeaseId::new()).unwrap().as_slice(),
            data
        );
        assert_eq!(storage.refs.lock().unwrap().get(&id), Some(&1));
    }

    #[test]
    fn a_release_that_nobody_asked_for_does_nothing() {
        let storage = SimpleTempDir::new().unwrap();
        let id = ContentId::for_bytes(b"never stored");
        storage.advise_lease_dropped(LeaseId::new(), id).unwrap();
        assert!(storage.refs.lock().unwrap().is_empty());
    }

    #[test]
    fn lease_by_content_increments_the_reference_without_reentrant_locking() {
        let storage = SimpleTempDir::new().unwrap();
        let data = b"leased content";
        let content_id = ContentId::for_bytes(data);

        storage.store(content_id, data, LeaseId::new()).unwrap();
        storage
            .lease_by_content(content_id, LeaseId::new())
            .unwrap();

        assert_eq!(storage.refs.lock().unwrap().get(&content_id), Some(&2));
    }
}
