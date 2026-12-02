use crate::Value;
use core::cmp::Ordering;
use core::iter::FromIterator;
use core::ops::{Deref, DerefMut};

#[cfg(not(feature = "std"))]
extern crate alloc;

use alloc::vec::Vec;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Array {
    inner: Vec<Value>,
}

/// Ordered by what the array holds, as `Eq` is: an array that is equal to
/// another is not less or greater than it, which is what a `BTreeMap` that has
/// arrays among its keys needs to find one again.
impl Ord for Array {
    fn cmp(&self, other: &Self) -> Ordering {
        self.inner.cmp(&other.inner)
    }
}

impl PartialOrd for Array {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl From<Vec<Value>> for Array {
    fn from(inner: Vec<Value>) -> Self {
        Self { inner }
    }
}

impl Drop for Array {
    fn drop(&mut self) {
        self.inner.drain(..).for_each(crate::drop::safely);
    }
}

fn take(mut array: Array) -> Vec<Value> {
    // Swap the real contents out, leaving `array` holding an empty vec so that
    // Array's Drop impl (which drains `inner` via safely()) is a no-op when it
    // runs. This replaces the previous ManuallyDrop + ptr::read dance with a
    // fully safe move that preserves the lazy Vec::IntoIter return type.
    core::mem::take(&mut array.inner)
}

impl Array {
    pub fn new() -> Self {
        Array { inner: Vec::new() }
    }
}

impl Deref for Array {
    type Target = Vec<Value>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for Array {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl IntoIterator for Array {
    type Item = Value;
    type IntoIter = <Vec<Value> as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        take(self).into_iter()
    }
}

impl<'a> IntoIterator for &'a Array {
    type Item = &'a Value;
    type IntoIter = <&'a Vec<Value> as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut Array {
    type Item = &'a mut Value;
    type IntoIter = <&'a mut Vec<Value> as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl FromIterator<Value> for Array {
    fn from_iter<I>(iter: I) -> Self
    where
        I: IntoIterator<Item = Value>,
    {
        Array {
            inner: Vec::from_iter(iter),
        }
    }
}
