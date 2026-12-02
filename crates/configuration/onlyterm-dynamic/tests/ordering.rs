use onlyterm_dynamic::{Array, Object, ToDynamic, Value};
use std::cmp::Ordering;
use std::collections::BTreeMap;

fn array(items: &[u64]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|i| Value::U64(*i))
            .collect::<Vec<_>>()
            .into(),
    )
}

fn object(pairs: &[(&str, u64)]) -> Value {
    let mut map = BTreeMap::new();
    for (key, value) in pairs {
        map.insert(key.to_dynamic(), Value::U64(*value));
    }
    Value::Object(map.into())
}

#[test]
fn arrays_that_are_equal_are_neither_less_nor_greater() {
    let a = Array::from(vec![Value::U64(1), Value::U64(2)]);
    let b = a.clone();

    assert_eq!(a, b);
    assert_eq!(a.cmp(&b), Ordering::Equal);
    assert_eq!(
        Array::from(vec![Value::U64(1)]).cmp(&Array::from(vec![Value::U64(1), Value::U64(0)])),
        Ordering::Less
    );
    assert_eq!(
        Array::from(vec![Value::U64(2)]).cmp(&Array::from(vec![Value::U64(1), Value::U64(9)])),
        Ordering::Greater
    );
}

#[test]
fn objects_that_are_equal_are_neither_less_nor_greater() {
    let a = object(&[("x", 1), ("y", 2)]);
    let b = a.clone();

    assert_eq!(a, b);
    assert_eq!(a.cmp(&b), Ordering::Equal);
    assert_eq!(
        object(&[("x", 1)]).cmp(&object(&[("x", 2)])),
        Ordering::Less
    );
}

#[test]
fn a_composite_key_is_found_again_by_an_equal_one() {
    let mut map: BTreeMap<Value, &str> = BTreeMap::new();
    map.insert(array(&[1, 2]), "array");
    map.insert(object(&[("a", 1)]), "object");

    // A clone lives somewhere else in memory: only its content is the same.
    assert_eq!(map.get(&array(&[1, 2])), Some(&"array"));
    assert_eq!(map.get(&object(&[("a", 1)])), Some(&"object"));
    assert_eq!(map.get(&array(&[1, 3])), None);
}

#[test]
fn strings_are_found_among_keys_of_every_kind() {
    let mut keys = vec![
        Value::Null,
        Value::Bool(false),
        Value::Bool(true),
        array(&[1]),
        array(&[2, 3]),
        object(&[("k", 1)]),
        Value::I64(-5),
        Value::F64(2.5.into()),
    ];
    for n in 0..30u64 {
        keys.push(Value::U64(n));
        keys.push(Value::String(format!("key{n:02}")));
    }
    let mut map = BTreeMap::new();
    for (index, key) in keys.iter().enumerate() {
        map.insert(key.clone(), Value::U64(index as u64));
    }
    let object = Object::from(map);

    for n in 0..30u64 {
        let name = format!("key{n:02}");
        assert!(object.get_by_str(&name).is_some(), "{name} was not found");
    }
    assert!(object.get_by_str("key99").is_none());
    assert!(object.get_by_str("").is_none());
    assert!(object.get_by_str("zzz").is_none());
}

#[test]
fn a_borrowed_string_stands_where_the_value_string_stands() {
    use onlyterm_dynamic::BorrowedKey;

    let string = Value::String("m".to_string());
    for other in [
        Value::Null,
        Value::Bool(true),
        array(&[1]),
        object(&[("a", 1)]),
        Value::U64(1),
        Value::I64(-1),
        Value::F64(1.0.into()),
    ] {
        assert_eq!(
            BorrowedKey::Str("m").cmp(&BorrowedKey::Value(&other)),
            string.cmp(&other),
            "{other:?}"
        );
        assert_eq!(
            BorrowedKey::Value(&other).cmp(&BorrowedKey::Str("m")),
            other.cmp(&string),
            "{other:?}"
        );
    }
    let other = Value::String("n".to_string());
    assert_eq!(
        BorrowedKey::Str("m").cmp(&BorrowedKey::Value(&other)),
        Ordering::Less
    );
}
