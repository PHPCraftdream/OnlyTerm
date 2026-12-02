//! A lease belongs to the store that issued it. The registered store is a
//! global that can be replaced, and what a lease does must not follow it.

use crate::simple_tempdir::SimpleTempDir;
use crate::{clear_storage, register_storage, BlobManager};
use std::sync::{Arc, Mutex, MutexGuard};

/// The registered store is global to the process.
static GLOBAL: Mutex<()> = Mutex::new(());

fn exclusive() -> MutexGuard<'static, ()> {
    GLOBAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn register_new_store() {
    register_storage(Arc::new(SimpleTempDir::new().unwrap())).unwrap();
}

const DATA: &[u8] = b"the same bytes in two stores";

#[test]
fn dropping_a_lease_of_a_replaced_store_leaves_the_same_content_of_the_new_one() {
    let _exclusive = exclusive();
    register_new_store();
    let old = BlobManager::store(DATA).unwrap();
    register_new_store();
    let new = BlobManager::store(DATA).unwrap();

    drop(old);

    assert_eq!(new.get_data().unwrap(), DATA);
    clear_storage();
}

#[test]
fn dropping_a_reader_of_a_replaced_store_leaves_the_same_content_of_the_new_one() {
    let _exclusive = exclusive();
    register_new_store();
    let old = BlobManager::store(DATA).unwrap();
    let reader = old.get_reader().unwrap();
    register_new_store();
    let new = BlobManager::store(DATA).unwrap();

    drop(reader);
    drop(old);

    assert_eq!(new.get_data().unwrap(), DATA);
    clear_storage();
}

#[test]
fn a_lease_reads_from_the_store_that_issued_it() {
    let _exclusive = exclusive();
    register_new_store();
    let old = BlobManager::store(DATA).unwrap();
    // The registered store is another one now, and has never seen this data.
    register_new_store();

    assert_eq!(old.get_data().unwrap(), DATA);
    let mut reader = old.get_reader().unwrap();
    let mut read = vec![];
    std::io::Read::read_to_end(&mut reader, &mut read).unwrap();
    assert_eq!(read, DATA);
    clear_storage();
}

#[test]
fn a_lease_does_not_need_a_registered_store_to_be_let_go_of() {
    let _exclusive = exclusive();
    register_new_store();
    let lease = BlobManager::store(DATA).unwrap();
    clear_storage();

    // Nothing is registered; the lease still reads and goes without a panic.
    assert_eq!(lease.get_data().unwrap(), DATA);
    drop(lease);
}
