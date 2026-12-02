//! What makes two color components the same, for `Eq` and `Hash` alike.
//!
//! Comparing `f32` with `==` calls `0.0` and `-0.0` equal, yet their bits
//! differ, so hashing the bits breaks the rule that equal values hash alike;
//! and `NaN != NaN` breaks `Eq` itself. Both are settled here by one
//! canonical form that the comparison and the hash share.

/// The bits of `value`, with every zero and every NaN given a single form.
pub(crate) fn canonical_bits(value: f32) -> u32 {
    if value == 0.0 {
        0
    } else if value.is_nan() {
        f32::NAN.to_bits()
    } else {
        value.to_bits()
    }
}

pub(crate) fn same_component(a: f32, b: f32) -> bool {
    canonical_bits(a) == canonical_bits(b)
}
