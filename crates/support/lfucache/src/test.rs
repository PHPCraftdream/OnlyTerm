use super::*;

#[derive(Debug)]
#[allow(dead_code)]
struct EntryData<'a, K, V> {
    freq: u16,
    last_tick: u32,
    key: &'a K,
    value: &'a V,
}

impl<'a, K, V> EntryData<'a, K, V> {
    fn new(item: &'a Entry<K, V>) -> Self {
        Self {
            freq: *item.freq.borrow(),
            last_tick: *item.last_tick.borrow(),
            key: &item.key,
            value: &item.value,
        }
    }
}

fn frequency_order<K, V, S>(cache: &LfuCache<K, V, S>) -> Vec<EntryData<'_, K, V>> {
    let mut entries = vec![];
    for item in cache.frequency_index.iter() {
        entries.push(EntryData::new(item));
    }
    entries
}

fn recency_order<K, V, S>(cache: &LfuCache<K, V, S>) -> Vec<EntryData<'_, K, V>> {
    let mut entries = vec![];
    for item in cache.recency_index.iter() {
        entries.push(EntryData::new(item));
    }
    entries
}

#[test]
fn decay() {
    let mut cache = LfuCacheU64::with_capacity(4);
    for i in 0..4 {
        cache.put(i, i);
        for _ in 0..i * 2 {
            cache.get(&i);
        }
    }
    k9::snapshot!(
        frequency_order(&cache),
        "
[
    EntryData {
        freq: 0,
        last_tick: 1,
        key: 0,
        value: 0,
    },
    EntryData {
        freq: 2,
        last_tick: 4,
        key: 1,
        value: 1,
    },
    EntryData {
        freq: 4,
        last_tick: 9,
        key: 2,
        value: 2,
    },
    EntryData {
        freq: 6,
        last_tick: 16,
        key: 3,
        value: 3,
    },
]
"
    );

    cache.get(&1);
    cache.get(&2);
    cache.put(10, 10);

    k9::snapshot!(
        frequency_order(&cache),
        "
[
    EntryData {
        freq: 0,
        last_tick: 19,
        key: 10,
        value: 10,
    },
    EntryData {
        freq: 3,
        last_tick: 17,
        key: 1,
        value: 1,
    },
    EntryData {
        freq: 5,
        last_tick: 18,
        key: 2,
        value: 2,
    },
    EntryData {
        freq: 6,
        last_tick: 16,
        key: 3,
        value: 3,
    },
]
"
    );

    cache.get(&10);
    cache.put(11, 11);
    // bump up freq of 11 so that we can displace 1 on the next put
    cache.get(&11);
    cache.get(&11);
    cache.get(&11);
    cache.get(&11);
    k9::snapshot!(
        frequency_order(&cache),
        "
[
    EntryData {
        freq: 3,
        last_tick: 17,
        key: 1,
        value: 1,
    },
    EntryData {
        freq: 4,
        last_tick: 25,
        key: 11,
        value: 11,
    },
    EntryData {
        freq: 5,
        last_tick: 18,
        key: 2,
        value: 2,
    },
    EntryData {
        freq: 6,
        last_tick: 16,
        key: 3,
        value: 3,
    },
]
"
    );

    cache.put(12, 12);
    k9::snapshot!(
        frequency_order(&cache),
        "
[
    EntryData {
        freq: 0,
        last_tick: 26,
        key: 12,
        value: 12,
    },
    EntryData {
        freq: 4,
        last_tick: 25,
        key: 11,
        value: 11,
    },
    EntryData {
        freq: 5,
        last_tick: 18,
        key: 2,
        value: 2,
    },
    EntryData {
        freq: 6,
        last_tick: 16,
        key: 3,
        value: 3,
    },
]
"
    );

    // Ensure that we're all non-zero
    for _ in 0..5 {
        cache.get(&2);
        cache.get(&11);
        cache.get(&12);
    }

    // and bump up the ticks so that we trigger decay for 3
    for _ in 0..10 {
        cache.get(&11);
    }

    // Note that key: 3 has freq 6 in this snapshot
    k9::snapshot!(
        frequency_order(&cache),
        "
[
    EntryData {
        freq: 5,
        last_tick: 41,
        key: 12,
        value: 12,
    },
    EntryData {
        freq: 6,
        last_tick: 16,
        key: 3,
        value: 3,
    },
    EntryData {
        freq: 10,
        last_tick: 39,
        key: 2,
        value: 2,
    },
    EntryData {
        freq: 19,
        last_tick: 51,
        key: 11,
        value: 11,
    },
]
"
    );

    // trigger an eviction. This will decay key 3's freq
    // and it will be evicted, even though key 12 in
    // the snapshot above had freq 5 when key 3 had freq 6.
    cache.put(42, 42);
    k9::snapshot!(
        frequency_order(&cache),
        "
[
    EntryData {
        freq: 0,
        last_tick: 52,
        key: 42,
        value: 42,
    },
    EntryData {
        freq: 5,
        last_tick: 41,
        key: 12,
        value: 12,
    },
    EntryData {
        freq: 10,
        last_tick: 39,
        key: 2,
        value: 2,
    },
    EntryData {
        freq: 19,
        last_tick: 51,
        key: 11,
        value: 11,
    },
]
"
    );
}

#[test]
fn eviction() {
    let mut cache = LfuCacheU64::with_capacity(8);
    for i in 0..8 {
        cache.put(i, i);
        for _ in 0..i {
            cache.get(&i);
        }
    }

    k9::assert_equal!(cache.len(), 8);
    cache.put(8, 8);
    k9::assert_equal!(cache.len(), 8);

    let freq = frequency_order(&cache);
    k9::assert_equal!(*freq[0].key, 8, "0 got evicted, so 8 is first");
    k9::snapshot!(
        freq,
        "
[
    EntryData {
        freq: 0,
        last_tick: 37,
        key: 8,
        value: 8,
    },
    EntryData {
        freq: 1,
        last_tick: 3,
        key: 1,
        value: 1,
    },
    EntryData {
        freq: 2,
        last_tick: 6,
        key: 2,
        value: 2,
    },
    EntryData {
        freq: 3,
        last_tick: 10,
        key: 3,
        value: 3,
    },
    EntryData {
        freq: 4,
        last_tick: 15,
        key: 4,
        value: 4,
    },
    EntryData {
        freq: 5,
        last_tick: 21,
        key: 5,
        value: 5,
    },
    EntryData {
        freq: 6,
        last_tick: 28,
        key: 6,
        value: 6,
    },
    EntryData {
        freq: 7,
        last_tick: 36,
        key: 7,
        value: 7,
    },
]
"
    );

    for i in 9..12 {
        cache.put(i, i);
        cache.get(&i);
    }
    k9::snapshot!(
        frequency_order(&cache),
        "
[
    EntryData {
        freq: 1,
        last_tick: 39,
        key: 9,
        value: 9,
    },
    EntryData {
        freq: 1,
        last_tick: 41,
        key: 10,
        value: 10,
    },
    EntryData {
        freq: 1,
        last_tick: 10,
        key: 3,
        value: 3,
    },
    EntryData {
        freq: 1,
        last_tick: 43,
        key: 11,
        value: 11,
    },
    EntryData {
        freq: 4,
        last_tick: 15,
        key: 4,
        value: 4,
    },
    EntryData {
        freq: 5,
        last_tick: 21,
        key: 5,
        value: 5,
    },
    EntryData {
        freq: 6,
        last_tick: 28,
        key: 6,
        value: 6,
    },
    EntryData {
        freq: 7,
        last_tick: 36,
        key: 7,
        value: 7,
    },
]
"
    );
}

#[test]
fn basic() {
    let mut cache = LfuCacheU64::<&'static str>::with_capacity(8);
    cache.put(1, "hello");
    cache.put(2, "there");

    k9::snapshot!(
        frequency_order(&cache),
        r#"
[
    EntryData {
        freq: 0,
        last_tick: 1,
        key: 1,
        value: "hello",
    },
    EntryData {
        freq: 0,
        last_tick: 2,
        key: 2,
        value: "there",
    },
]
"#
    );

    cache.get(&1);
    cache.get(&1);
    cache.get(&1);
    cache.get(&2);

    k9::snapshot!(
        frequency_order(&cache),
        r#"
[
    EntryData {
        freq: 1,
        last_tick: 6,
        key: 2,
        value: "there",
    },
    EntryData {
        freq: 3,
        last_tick: 5,
        key: 1,
        value: "hello",
    },
]
"#
    );

    k9::snapshot!(
        recency_order(&cache),
        r#"
[
    EntryData {
        freq: 1,
        last_tick: 6,
        key: 2,
        value: "there",
    },
    EntryData {
        freq: 3,
        last_tick: 5,
        key: 1,
        value: "hello",
    },
]
"#
    );

    cache.get(&1);
    k9::snapshot!(
        recency_order(&cache),
        r#"
[
    EntryData {
        freq: 4,
        last_tick: 7,
        key: 1,
        value: "hello",
    },
    EntryData {
        freq: 1,
        last_tick: 6,
        key: 2,
        value: "there",
    },
]
"#
    );
}

/// A key whose `Hash` can be made to panic or to give another value than at
/// the insertion, like a user type with interior mutability would.
#[derive(Clone, Debug)]
struct ProbeKey {
    id: u32,
    poisoned: Rc<std::cell::Cell<bool>>,
    salt: Rc<std::cell::Cell<u64>>,
}

impl ProbeKey {
    fn standalone(id: u32) -> Self {
        Self::shared(id, &Rc::default(), &Rc::default())
    }

    fn shared(
        id: u32,
        poisoned: &Rc<std::cell::Cell<bool>>,
        salt: &Rc<std::cell::Cell<u64>>,
    ) -> Self {
        Self {
            id,
            poisoned: Rc::clone(poisoned),
            salt: Rc::clone(salt),
        }
    }
}

impl PartialEq for ProbeKey {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for ProbeKey {}

impl Hash for ProbeKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        assert!(!self.poisoned.get(), "hashed a poisoned key");
        self.id.hash(state);
        self.salt.get().hash(state);
    }
}

/// A value whose `Drop` panics while armed.
struct DropBomb(Rc<std::cell::Cell<bool>>);

impl Drop for DropBomb {
    fn drop(&mut self) {
        if self.0.get() && !std::thread::panicking() {
            panic!("drop of an armed value");
        }
    }
}

/// Every index holds the same entries, and every entry sits in the bucket its
/// stored hash points to.
fn assert_consistent<K, V, S>(cache: &LfuCache<K, V, S>) {
    k9::assert_equal!(cache.frequency_index.iter().count(), cache.len, "frequency");
    k9::assert_equal!(cache.recency_index.iter().count(), cache.len, "recency");
    let mut hashed = 0;
    for (index, bucket) in cache.buckets.iter().enumerate() {
        for entry in bucket.iter() {
            hashed += 1;
            k9::assert_equal!(
                (entry.hash as usize) % cache.buckets.len(),
                index,
                "bucket of an entry"
            );
        }
    }
    k9::assert_equal!(hashed, cache.len, "hash buckets");
}

#[test]
fn eviction_does_not_hash_the_stored_key() {
    let poisoned = Rc::new(std::cell::Cell::new(false));
    let salt = Rc::new(std::cell::Cell::new(0));
    let mut cache: LfuCache<ProbeKey, u32> = LfuCache::with_capacity(40);
    for id in 0..40 {
        cache.put(ProbeKey::shared(id, &poisoned, &salt), id);
    }

    // From here on hashing a stored key panics; evicting one must not do it.
    poisoned.set(true);
    cache.put(ProbeKey::standalone(100), 100);

    k9::assert_equal!(cache.len(), 40);
    assert_consistent(&cache);
    k9::assert_equal!(cache.get(&ProbeKey::standalone(100)), Some(&100));
}

#[test]
fn growing_the_hash_does_not_hash_the_stored_keys() {
    let poisoned = Rc::new(std::cell::Cell::new(false));
    let salt = Rc::new(std::cell::Cell::new(0));
    let mut cache: LfuCache<ProbeKey, u32> = LfuCache::with_capacity(40);
    k9::assert_equal!(cache.buckets.len(), 4);
    for id in 0..2 {
        cache.put(ProbeKey::shared(id, &poisoned, &salt), id);
    }

    // The third entry makes the buckets grow, which moves the first two.
    poisoned.set(true);
    cache.put(ProbeKey::standalone(2), 2);

    k9::assert_equal!(cache.buckets.len(), 8);
    assert_consistent(&cache);
    for id in 0..3 {
        k9::assert_equal!(cache.get(&ProbeKey::standalone(id)), Some(&id));
    }
}

#[test]
fn eviction_unlinks_from_the_bucket_the_entry_was_put_in() {
    let poisoned = Rc::new(std::cell::Cell::new(false));
    let salt = Rc::new(std::cell::Cell::new(0));
    let mut cache: LfuCache<ProbeKey, u32> = LfuCache::with_capacity(40);
    for id in 0..40 {
        cache.put(ProbeKey::shared(id, &poisoned, &salt), id);
    }

    // The stored keys now hash to other values than when they were put.
    salt.set(7);
    for id in 100..140 {
        cache.put(ProbeKey::standalone(id), id);
        // Used once, so that the old entries (never used) are the ones to go.
        cache.get(&ProbeKey::standalone(id));
        assert_consistent(&cache);
    }

    k9::assert_equal!(cache.len(), 40);
    for id in 100..140 {
        k9::assert_equal!(cache.get(&ProbeKey::standalone(id)), Some(&id));
    }
}

#[test]
fn replacing_a_value_whose_drop_panics_keeps_the_indices_in_step() {
    let armed = Rc::new(std::cell::Cell::new(false));
    let mut cache = LfuCacheU64::<DropBomb>::with_capacity(8);
    cache.put(1, DropBomb(Rc::clone(&armed)));
    cache.put(2, DropBomb(Rc::default()));

    armed.set(true);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cache.put(1, DropBomb(Rc::default()));
    }));

    assert!(result.is_err(), "the old value was dropped");
    k9::assert_equal!(cache.len(), 2);
    assert_consistent(&cache);
}

#[test]
fn evicting_a_value_whose_drop_panics_keeps_the_indices_in_step() {
    let armed = Rc::new(std::cell::Cell::new(false));
    let mut cache = LfuCacheU64::<DropBomb>::with_capacity(8);
    // Key 0 is the least used, so it is the one evicted.
    cache.put(0, DropBomb(Rc::clone(&armed)));
    for id in 1..8 {
        cache.put(id, DropBomb(Rc::default()));
        cache.get(&id);
    }

    armed.set(true);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cache.put(8, DropBomb(Rc::default()));
    }));

    assert!(result.is_err(), "the evicted value was dropped");
    k9::assert_equal!(cache.len(), 7);
    assert_consistent(&cache);
}

#[test]
fn zero_capacity_stores_nothing_and_does_not_hang() {
    let mut cache = LfuCacheU64::<&'static str>::with_capacity(0);
    cache.put(1, "hello");
    cache.put(1, "again");
    assert!(cache.get(&1).is_none());
    assert_eq!(cache.len, 0);
}

#[test]
fn a_very_old_entry_still_decays() {
    let mut cache = LfuCacheU64::with_capacity(4);
    cache.put(1, 1);
    for _ in 0..20 {
        cache.get(&1);
    }
    // An age of exactly 655_360 ticks used to truncate to a delta of 0.
    cache.tick = cache.tick.wrapping_add(655_360);
    cache.decay_least_recent();
    assert_eq!(frequency_order(&cache)[0].freq, 0);
}

#[test]
fn ticks_wrap_instead_of_overflowing() {
    let mut cache = LfuCacheU64::with_capacity(4);
    cache.tick = u32::MAX;
    cache.put(1, 1);
    assert_eq!(cache.tick, 0);
    assert_eq!(cache.get(&1), Some(&1));
}

#[test]
fn capacity_can_go_to_zero_and_back_on_a_config_reload() {
    fn zero(_: &ConfigHandle) -> usize {
        0
    }
    fn one(_: &ConfigHandle) -> usize {
        1
    }
    let config = onlyterm_config::configuration();
    let mut cache = LfuCacheU64::<&'static str>::with_capacity(1);
    cache.put(1, "a");
    assert_eq!(cache.get(&1), Some(&"a"));

    cache.cap_func = zero;
    cache.update_config(&config);
    assert_eq!(cache.len, 0, "shrinking to zero empties the cache");
    cache.put(2, "b");
    assert_eq!(cache.len, 0, "a disabled cache stores nothing");

    cache.cap_func = one;
    cache.update_config(&config);
    cache.put(3, "c");
    assert_eq!(cache.get(&3), Some(&"c"));
}

#[test]
fn a_cache_constructed_with_zero_capacity_stores_nothing() {
    fn zero(_: &ConfigHandle) -> usize {
        0
    }
    let config = onlyterm_config::configuration();
    let mut cache = LfuCacheU64::<&'static str>::new("hit", "miss", zero, &config);
    cache.put(1, "a");
    assert!(cache.get(&1).is_none());
    assert_eq!(cache.len, 0);
}
