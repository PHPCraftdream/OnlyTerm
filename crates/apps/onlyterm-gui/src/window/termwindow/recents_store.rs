//! Small lists of recent choices that windows in several processes add to.
//!
//! Two windows that read the file, add their choice and write it back lose one
//! of the choices, and a write that is cut short loses the file: so the
//! change is made while a lock on a file beside it is held, and the new
//! content replaces the old whole, by a rename of a finished file.

use anyhow::Context;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

pub fn read<T: DeserializeOwned>(path: &Path) -> anyhow::Result<Vec<T>> {
    let file = std::fs::File::open(path)?;
    Ok(serde_json::from_reader(file)?)
}

/// Makes the list in `path` what `change` makes of it. A file that is not
/// there, or that is not a list, counts as an empty one.
pub fn update<T>(path: &Path, change: impl FnOnce(Vec<T>) -> Vec<T>) -> anyhow::Result<()>
where
    T: Serialize + DeserializeOwned,
{
    let dir = path
        .parent()
        .context("the file of the recent choices has no folder")?;
    std::fs::create_dir_all(dir)?;

    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_name)
        .with_context(|| format!("opening {}", Path::new(&lock_name).display()))?;
    // Held until `lock` is dropped, at the end of this function.
    lock.lock().context("locking the recent choices")?;

    let current = read(path).unwrap_or_default();
    let json = serde_json::to_vec(&change(current))?;

    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(&json)?;
    temp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_made() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent.json");
        update(&path, |mut list: Vec<u32>| {
            list.push(1);
            list
        })
        .unwrap();
        assert_eq!(read::<u32>(&path).unwrap(), [1]);
    }

    #[test]
    fn a_file_that_is_not_a_list_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent.json");
        std::fs::write(&path, "{ this is not a list").unwrap();
        update(&path, |mut list: Vec<u32>| {
            list.push(7);
            list
        })
        .unwrap();
        assert_eq!(read::<u32>(&path).unwrap(), [7]);
    }

    #[test]
    fn writers_at_the_same_time_lose_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent.json");

        std::thread::scope(|scope| {
            for writer in 0..4u32 {
                let path = &path;
                scope.spawn(move || {
                    for n in 0..25u32 {
                        update(path, |mut list: Vec<u32>| {
                            list.push(writer * 100 + n);
                            list
                        })
                        .unwrap();
                    }
                });
            }
        });

        let mut all = read::<u32>(&path).unwrap();
        all.sort_unstable();
        let expected: Vec<u32> = (0..4u32)
            .flat_map(|writer| (0..25u32).map(move |n| writer * 100 + n))
            .collect();
        assert_eq!(all, expected);
    }

    #[test]
    fn nothing_is_left_beside_the_file_but_its_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent.json");
        for n in 0..5u32 {
            update(&path, |mut list: Vec<u32>| {
                list.push(n);
                list
            })
            .unwrap();
        }
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["recent.json", "recent.json.lock"]);
    }
}
