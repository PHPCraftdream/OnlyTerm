use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn leaked_palette() -> &'static Palette {
    Box::leak(Box::new(Palette::default()))
}

fn empty_cache() -> Mutex<HashMap<String, &'static Palette>> {
    Mutex::new(HashMap::new())
}

#[test]
fn a_name_that_was_found_is_resolved_once() {
    let cache = empty_cache();
    let calls = AtomicUsize::new(0);
    let resolve = || {
        calls.fetch_add(1, Ordering::SeqCst);
        Some(leaked_palette())
    };

    let first = cached_lookup(&cache, "scheme", resolve).unwrap();
    let second = cached_lookup(&cache, "scheme", || panic!("it is kept already")).unwrap();

    assert!(std::ptr::eq(first, second));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_name_that_is_not_found_is_not_kept() {
    let cache = empty_cache();
    for n in 0..100 {
        assert!(cached_lookup(&cache, &format!("no such scheme {n}"), || None).is_none());
    }
    assert!(cache.lock().unwrap().is_empty());
}

#[test]
fn a_name_that_was_missing_can_be_found_later() {
    let cache = empty_cache();
    assert!(cached_lookup(&cache, "late", || None).is_none());
    assert!(cached_lookup(&cache, "late", || Some(leaked_palette())).is_some());
}

#[test]
fn callers_at_the_same_time_share_one_palette() {
    let cache = empty_cache();
    let calls = AtomicUsize::new(0);

    let found: Vec<usize> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let palette = cached_lookup(&cache, "shared", || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        // Long enough for the others to arrive and wait.
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        Some(leaked_palette())
                    })
                    .unwrap();
                    palette as *const Palette as usize
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(found.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
fn a_bundled_scheme_is_found_and_a_made_up_one_is_not() {
    let (name, _) = scheme_data::SCHEMES[0];
    let first = lookup_default_scheme(name).expect("a bundled scheme");
    let second = lookup_default_scheme(name).expect("a bundled scheme");
    assert!(std::ptr::eq(first, second));

    assert!(lookup_default_scheme("this is not a color scheme").is_none());
    assert!(!SCHEME_CACHE
        .lock()
        .unwrap()
        .contains_key("this is not a color scheme"));
}
