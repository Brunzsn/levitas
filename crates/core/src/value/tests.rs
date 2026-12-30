use super::*;

use super::*;

use std::cmp::Ordering;


fn raw_map(pairs: Vec<(Value, Value)>) -> Value { Value::Map(Rc::new(MapVal::new(pairs))) }


/// Append 24 distinct pad entries so the resulting map exceeds
/// `MAP_EQ_LINEAR_THRESHOLD` and exercises the indexed equality
/// path; both sides of a comparison get identical pads.
fn padded_pairs(mut pairs: Vec<(Value, Value)>) -> Vec<(Value, Value)> {
    for i in 0..24 {
        pairs.push((Value::str_owned(format!("pad{i}")), Value::int(i)));
    }
    pairs
}


fn padded_map(pairs: Vec<(Value, Value)>) -> Value {
    raw_map(padded_pairs(pairs))
}


fn nan() -> Value { Value::float(f64::NAN) }


// -- hash side-index ------------------------------------------
// These tests inspect the private index state directly: the
// observable contract is that indexed results always equal the
// linear free-function scans, while the state transitions
// (lazy build above the threshold, maintained insert, discard
// on remove/clear/COW/make_map_mut, Unsupported fallback) keep
// the retained-memory bound the MapVal docs promise.

fn int_map(n: i64) -> Value {
    Value::map((0..n).map(|i| (Value::int(i), Value::int(i * 10))).collect())
        .expect("distinct int keys")
}


/// (first.len(), first.capacity(), extra.len()) for a Ready
/// index, None for no index yet; panics on Unsupported (tests
/// that expect it use map_index_unsupported).
fn ready_stats(m: &Value) -> Option<(usize, usize, usize)> {
    match m {
        Value::Map(rc) => match &*rc.index.borrow() {
            Some(MapIndexState::Ready(idx)) => {
                Some((idx.first.len(), idx.first.capacity(), idx.extra.len()))
            }
            Some(MapIndexState::Unsupported) => {
                panic!("expected Ready, got Unsupported")
            }
            None => None,
        },
        other => panic!("expected map, got {}", other.type_name()),
    }
}


fn map_index_unsupported(m: &Value) -> bool {
    match m {
        Value::Map(rc) => {
            matches!(&*rc.index.borrow(), Some(MapIndexState::Unsupported))
        }
        _ => false,
    }
}


fn record_value(name: &str, field_names: &[&str], values: Vec<Value>) -> Value {
    Value::Record(Rc::new(RecordVal {
        typ: Rc::new(RecordTypeVal::new(name, field_names.iter().map(|f| f.to_string()).collect())),
        fields: values,
    }))
}


fn enum_value(name: &str, variant: &str, fields: Vec<(&str, Value)>) -> Value {
    Value::EnumValue(Rc::new(EnumVal::new(
        Rc::new(EnumTypeVal::new(
            name,
            vec![EnumVariantVal::new(variant, fields.iter().map(|(n, _)| n.to_string()).collect())],
        )),
        variant,
        fields.into_iter().map(|(n, v)| (n.to_string(), v)).collect(),
    )))
}

struct CountingWriter {
    bytes: usize,
    calls: usize,
}


impl fmt::Write for CountingWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.calls += 1;
        self.bytes += s.len();
        Ok(())
    }
}


struct CappedWriter {
    out: String,
    chars: usize,
    limit: usize,
}


impl fmt::Write for CappedWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for ch in s.chars() {
            if self.chars >= self.limit {
                return Err(fmt::Error);
            }
            self.out.push(ch);
            self.chars += 1;
        }
        Ok(())
    }
}

mod maps;
mod repr;
mod containers;
mod scalars;
