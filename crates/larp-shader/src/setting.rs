//! Thread-local settings of a translation, each set for the length of a call
//! and put back however the call ends: a pipeline worker that catches a panic
//! in a translation goes on translating on the same thread, and a setting the
//! unwound one left on would change every program translated there after it
//! (after ka1qux, clancy-larp 13ba01b).

use std::cell::Cell;
use std::thread::LocalKey;

/// Runs `f` with `key` set to `value` on this thread, then puts back what it
/// held before, also when `f` unwinds.
pub(crate) fn with<T: Copy + 'static, R>(key: &'static LocalKey<Cell<T>>, value: T, f: impl FnOnce() -> R) -> R {
    struct PutBack<T: Copy + 'static>(&'static LocalKey<Cell<T>>, T);
    impl<T: Copy + 'static> Drop for PutBack<T> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }
    let _put_back = PutBack(key, key.replace(value));
    f()
}
