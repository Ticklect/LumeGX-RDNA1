//! How many recording threads the title gets where nothing names a number: one
//! rule, for the layer that sets them and for the launcher that shows it.

/// The recording threads a PC of `logical` processors gets by itself: six with
/// twelve or fewer, eight with more.
pub fn auto_threads(logical: usize) -> usize {
    if logical <= 12 { 6 } else { 8 }
}

#[cfg(test)]
#[test]
fn six_up_to_twelve_processors_and_eight_above() {
    assert_eq!([1, 8, 12, 13, 16, 32].map(auto_threads), [6, 6, 6, 8, 8, 8]);
}
