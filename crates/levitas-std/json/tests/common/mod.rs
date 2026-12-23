//! Shared integration-test helpers: the allocation-counting allocator
//! re-exported from the dev-only `levitas-std-test-support` crate, plus JSON
//! fixture builders.

pub use levitas_std_test_support::{Counts, CountingAlloc};

/// The parse_medium bench shape: `objects` objects with id/name/values
/// keys under a root array.
pub fn medium_text(objects: usize) -> String {
    let mut text = String::from("[");
    for i in 0..objects {
        if i > 0 {
            text.push(',');
        }
        text.push_str(&format!(
            "{{\"id\":{i},\"name\":\"item{i}\",\"values\":[{},{},{},{}]}}",
            i * 4 + 1,
            i * 4 + 2,
            i * 4 + 3,
            i * 4 + 4
        ));
    }
    text.push(']');
    text
}
