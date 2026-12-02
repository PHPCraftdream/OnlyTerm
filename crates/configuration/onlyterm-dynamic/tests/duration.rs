use onlyterm_dynamic::{FromDynamic, Value};
use ordered_float::OrderedFloat;
use std::time::Duration;

fn duration_of(seconds: f64) -> Result<Duration, onlyterm_dynamic::Error> {
    Duration::from_dynamic(&Value::F64(OrderedFloat(seconds)), Default::default())
}

#[test]
fn a_duration_is_read_from_seconds() {
    assert_eq!(duration_of(1.5).unwrap(), Duration::from_millis(1500));
    assert_eq!(duration_of(0.0).unwrap(), Duration::ZERO);
}

#[test]
fn a_number_that_is_no_duration_is_an_error_not_a_panic() {
    for bad in [
        -1.0,
        -0.001,
        f64::INFINITY,
        f64::NEG_INFINITY,
        1e30,
        f64::MAX,
    ] {
        let err = duration_of(bad).expect_err(&format!("{bad} is no duration"));
        assert!(err.to_string().contains("not a duration"), "{bad}: {err}");
    }
}

#[test]
fn a_duration_is_read_from_an_integer_too() {
    let value = Value::U64(3);
    assert_eq!(
        Duration::from_dynamic(&value, Default::default()).unwrap(),
        Duration::from_secs(3)
    );
    let negative = Value::I64(-3);
    assert!(Duration::from_dynamic(&negative, Default::default()).is_err());
}
