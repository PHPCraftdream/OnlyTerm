use crate::Value;
use core::cmp::Ordering;
use core::ops::{Deref, DerefMut};

#[cfg(not(feature = "std"))]
extern crate alloc;

use alloc::borrow::Borrow;
use alloc::collections::BTreeMap;

/// We'd like to avoid allocating when resolving struct fields,
/// so this is the borrowed version of Value.
/// It's a bit involved to make this work; more details can be
/// found in the excellent guide here:
/// <https://github.com/sunshowers/borrow-complex-key-example/blob/master/src/lib.rs>
#[derive(Copy, Clone, Debug, PartialEq, Hash, Eq)]
pub enum BorrowedKey<'a> {
    Value(&'a Value),
    Str(&'a str),
}

/// Where a string stands among the other values: the same place `Value` puts
/// `Value::String` (after `Null` and `Bool`, before everything else), so that
/// looking a key up by a borrowed string walks the map the way it was built.
fn compare_str_with_value(text: &str, value: &Value) -> Ordering {
    match value {
        Value::String(other) => text.cmp(other.as_str()),
        Value::Null | Value::Bool(_) => Ordering::Greater,
        Value::Array(_) | Value::Object(_) | Value::U64(_) | Value::I64(_) | Value::F64(_) => {
            Ordering::Less
        }
    }
}

impl<'a> Ord for BorrowedKey<'a> {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (BorrowedKey::Str(a), BorrowedKey::Str(b)) => a.cmp(b),
            (BorrowedKey::Value(a), BorrowedKey::Value(b)) => a.cmp(b),
            (BorrowedKey::Str(a), BorrowedKey::Value(b)) => compare_str_with_value(a, b),
            (BorrowedKey::Value(a), BorrowedKey::Str(b)) => compare_str_with_value(b, a).reverse(),
        }
    }
}

impl<'a> PartialOrd for BorrowedKey<'a> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub trait ObjectKeyTrait {
    fn key<'k>(&'k self) -> BorrowedKey<'k>;
}

impl ObjectKeyTrait for Value {
    fn key<'k>(&'k self) -> BorrowedKey<'k> {
        match self {
            Value::String(s) => BorrowedKey::Str(s.as_str()),
            v => BorrowedKey::Value(v),
        }
    }
}

impl<'a> ObjectKeyTrait for BorrowedKey<'a> {
    fn key<'k>(&'k self) -> BorrowedKey<'k> {
        *self
    }
}

impl<'a> Borrow<dyn ObjectKeyTrait + 'a> for Value {
    fn borrow(&self) -> &(dyn ObjectKeyTrait + 'a) {
        self
    }
}

impl<'a> PartialEq for dyn ObjectKeyTrait + 'a {
    fn eq(&self, other: &Self) -> bool {
        self.key().eq(&other.key())
    }
}

impl<'a> Eq for dyn ObjectKeyTrait + 'a {}

impl<'a> PartialOrd for dyn ObjectKeyTrait + 'a {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<'a> Ord for dyn ObjectKeyTrait + 'a {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

impl<'a> core::hash::Hash for dyn ObjectKeyTrait + 'a {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.key().hash(state)
    }
}

#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Object {
    inner: BTreeMap<Value, Value>,
}

impl Object {
    pub fn get_by_str(&self, field_name: &str) -> Option<&Value> {
        self.inner
            .get(&BorrowedKey::Str(field_name) as &dyn ObjectKeyTrait)
    }
}

impl core::fmt::Debug for Object {
    fn fmt(&self, fmt: &mut core::fmt::Formatter) -> core::fmt::Result {
        self.inner.fmt(fmt)
    }
}

/// Ordered by what the object holds, as `Eq` is.
impl Ord for Object {
    fn cmp(&self, other: &Self) -> Ordering {
        self.inner.cmp(&other.inner)
    }
}

impl PartialOrd for Object {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        for (_, child) in core::mem::take(&mut self.inner) {
            crate::drop::safely(child);
        }
    }
}

impl From<BTreeMap<Value, Value>> for Object {
    fn from(inner: BTreeMap<Value, Value>) -> Self {
        Self { inner }
    }
}

impl Deref for Object {
    type Target = BTreeMap<Value, Value>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for Object {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

fn take(mut object: Object) -> BTreeMap<Value, Value> {
    // Swap the real contents out, leaving `object` holding an empty map so that
    // Object's Drop impl (which drains `inner` via safely()) is a no-op when it
    // runs. This replaces the previous ManuallyDrop + ptr::read dance with a
    // fully safe move that preserves the lazy BTreeMap::IntoIter return type.
    core::mem::take(&mut object.inner)
}

impl IntoIterator for Object {
    type Item = (Value, Value);
    type IntoIter = <BTreeMap<Value, Value> as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        take(self).into_iter()
    }
}

impl<'a> IntoIterator for &'a Object {
    type Item = (&'a Value, &'a Value);
    type IntoIter = <&'a BTreeMap<Value, Value> as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut Object {
    type Item = (&'a Value, &'a mut Value);
    type IntoIter = <&'a mut BTreeMap<Value, Value> as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl FromIterator<(Value, Value)> for Object {
    fn from_iter<I>(iter: I) -> Self
    where
        I: IntoIterator<Item = (Value, Value)>,
    {
        Object {
            inner: BTreeMap::from_iter(iter),
        }
    }
}
