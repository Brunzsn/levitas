//! Map value representation, index/COW state, and map lookup/equality helpers.

use super::*;

/// Hash side-index state for a map larger than the linear threshold.
/// Ready maps a key hash (from value_equality_hash, the same contract map
/// construction/equality already use) to entry positions in ascending
/// (insertion) order: the first position for a hash is stored inline and
/// only hashes shared by distinct keys (true hash collisions, or duplicate
/// keys in a raw pair list) get an extra side list. `Unsupported` records
/// that the index could not be built because at least one key is not
/// indexable (`value_equality_hash` is `None`: host values, NaN-bearing or
/// duplicate-key composite keys), so lookups on that map permanently fall
/// back to the linear scan until the next mutation invalidates the state.
#[derive(Debug)]
pub(super) enum MapIndexState {
    Ready(MapIndex),
    Unsupported,
}

#[derive(Debug)]
pub(super) struct MapIndex {
    pub(super) first: HashMap<u64, usize>,
    pub(super) extra: HashMap<u64, Vec<usize>>,
}

impl MapIndex {
    pub(super) fn insert_position(&mut self, hash: u64, pos: usize) {
        match self.first.entry(hash) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(pos);
            }
            std::collections::hash_map::Entry::Occupied(_) => {
                self.extra.entry(hash).or_default().push(pos);
            }
        }
    }
}

/// Candidate positions for one hash in a Ready index, copied out
/// of the RefCell so no index borrow is held while candidate keys
/// are compared with real Value equality. The common case (one
/// candidate, no collisions) copies no Vec at all.
pub(super) enum MapCandidates {
    Empty,
    One(usize, Option<Vec<usize>>),
    Unsupported,
}

/// Insertion-ordered map payload: the ordered pair Vec stays
/// the single source of truth (iteration, keys/values/items,
/// repr, equality, transfer snapshots and the contiguous
/// map_pairs/as_map_slice views all read it unchanged), and a
/// lazily built hash side-index makes lookups/inserts on large maps
/// expected O(1) instead of a linear scan with deep equality per
/// entry. The index is interior (RefCell) because lookups take
/// &Value; it stores only hashes and positions -- no Values -- so
/// it adds no cycle-collector edges and retains no removed keys.
///
/// Lifecycle (every transition is in this module):
/// - Maps with at most MAP_INDEX_THRESHOLD pairs never build an
///   index and retain no index memory.
/// - The first indexed lookup/insert-position search above the
///   threshold builds the index; a map with any non-indexable key
///   records Unsupported (O(1) retained) and stays linear.
/// - Maintained mutations (Value::map_insert/map_insert_str/
///   map_remove/map_clear) keep a Ready index current on
///   insert/replace and remove (the removed position is dropped from
///   its hash bucket and later positions shift down with the pair
///   Vec), and discard it on clear or when a removal shrinks the map
///   to the linear-scan threshold or below.
/// - The raw mutable-Vec escape hatch (make_map_mut*) discards the
///   index before handing out the slice, so direct push/remove/
///   clear/assignment through it can never leave a stale index.
/// - COW clones (the copies in make_map_mut* and the maintained
///   mutators) start with no index and rebuild lazily;
///   the shared original keeps its index untouched (alias isolation).
///
/// Retained-memory bound for a Ready map of N entries: one
/// HashMap entry per distinct key hash in first (plus one
/// extra entry per colliding hash, each holding its overflow
/// positions). Measured in the map_index unit tests: a 1024-entry
/// all-distinct-key map retains a 1024-entry first table
/// (HashMap::capacity 1792) and no extra table -- 64 entries
/// measure capacity 112 and 256 entries capacity 448; small maps
/// retain nothing.
#[derive(Debug)]
pub struct MapVal {
    pub(super) pairs: Vec<(Value, Value)>,
    pub(super) index: RefCell<Option<MapIndexState>>,
}

impl Clone for MapVal {
    /// Cloning a map payload (the COW copy) clones the pairs and
    /// drops the side-index; the clone rebuilds it lazily on its
    /// first indexed search above the threshold.
    fn clone(&self) -> Self {
        MapVal {
            pairs: self.pairs.clone(),
            index: RefCell::new(None),
        }
    }
}

impl MapVal {
    /// Raw pair-list constructor with no index and no validation.
    /// Checked map construction (NaN rejection, duplicate folding) is
    /// Value::map.
    pub fn new(pairs: Vec<(Value, Value)>) -> Self {
        MapVal {
            pairs,
            index: RefCell::new(None),
        }
    }

    /// The ordered pair list (source of truth; see the type docs).
    pub fn pairs(&self) -> &Vec<(Value, Value)> {
        &self.pairs
    }

    /// Build the side-index from the current pairs and store it,
    /// recording Unsupported when any key is not indexable. Runs
    /// with no index borrow held (hashing a composite key may run
    /// equality checks); the result is stored afterwards. Pairs
    /// cannot change during the build (mutation needs exclusive
    /// access to a Value or the make_map_mut escape hatch, both of
    /// which discard/rebuild), and a reentrant build triggered from
    /// host equality code would store an equivalent index first.
    pub(super) fn build_index(&self) {
        let mut index = MapIndex {
            first: HashMap::with_capacity(self.pairs.len()),
            extra: HashMap::new(),
        };
        for (pos, (key, _)) in self.pairs.iter().enumerate() {
            match value_equality_hash(key) {
                Some(hash) => index.insert_position(hash, pos),
                None => {
                    *self.index.borrow_mut() = Some(MapIndexState::Unsupported);
                    return;
                }
            }
        }
        *self.index.borrow_mut() = Some(MapIndexState::Ready(index));
    }

    pub(super) fn ensure_index(&self) {
        if self.index.borrow().is_none() {
            self.build_index();
        }
    }

    /// Candidate positions for hash, or Unsupported when this
    /// map has a non-indexable key (caller falls back to linear).
    pub(super) fn candidates(&self, hash: u64) -> MapCandidates {
        self.ensure_index();
        let state = self.index.borrow();
        match &*state {
            Some(MapIndexState::Ready(index)) => match index.first.get(&hash) {
                Some(&first) => {
                    MapCandidates::One(first, index.extra.get(&hash).cloned())
                }
                None => MapCandidates::Empty,
            },
            _ => MapCandidates::Unsupported,
        }
    }

    /// First position whose key satisfies matches, in pair order.
    /// hash is the search key hash (None when the search key is not
    /// indexable); matches is the exact first-match predicate of the
    /// linear scan (existing key on the left of ==, as in map_position),
    /// so hash collisions are skipped by real equality and duplicate keys
    /// resolve to the first entry. With
    /// build=false a missing index stays missing (linear scan)
    /// instead of being built -- used when a COW mutation follows
    /// immediately, since the clone would drop a just-built index
    /// (and building on a shared payload would charge the
    /// allocation to a mutation that clones anyway; see
    /// cow_capacity_allocations).
    pub(super) fn position_with_build(
        &self,
        hash: Option<u64>,
        build: bool,
        mut matches: impl FnMut(&Value) -> bool,
    ) -> Option<usize> {
        let hash = match hash {
            Some(hash) if self.pairs.len() > MAP_INDEX_THRESHOLD => hash,
            _ => {
                return self.pairs.iter().position(|(key, _)| matches(key));
            }
        };
        if !build && self.index.borrow().is_none() {
            return self.pairs.iter().position(|(key, _)| matches(key));
        }
        match self.candidates(hash) {
            MapCandidates::Empty => None,
            MapCandidates::Unsupported => {
                self.pairs.iter().position(|(key, _)| matches(key))
            }
            MapCandidates::One(first, extra) => {
                if matches(&self.pairs[first].0) {
                    return Some(first);
                }
                extra?.into_iter().find(|&pos| matches(&self.pairs[pos].0))
            }
        }
    }

    /// Insert-or-replace at a position already found by
    /// `position_with_build` (positions are unchanged by the COW copy that
    /// precedes this call). Replacement touches only the value: the
    /// first key object and its position -- and therefore the index
    /// -- stay. A genuine append maintains a Ready index, or
    /// demotes it to Unsupported when the new key is not indexable
    /// (a later indexable search could equal it in the
    /// existing-key-first direction even though its hash is None,
    /// e.g. asymmetric duplicate-key map keys). With no index yet,
    /// none is built here: the next indexed search builds lazily.
    /// The key is made lazily so a string-key replace allocates no
    /// key (as map_insert_str guarantees).
    pub(super) fn insert_at(
        &mut self,
        pos: Option<usize>,
        key_hash: Option<u64>,
        make_key: impl FnOnce() -> Value,
        value: Value,
    ) {
        match pos {
            Some(pos) => {
                self.pairs[pos].1 = value;
            }
            None => {
                let pos = self.pairs.len();
                self.pairs.push((make_key(), value));
                match self.index.get_mut() {
                    Some(MapIndexState::Ready(index)) => match key_hash {
                        Some(hash) => index.insert_position(hash, pos),
                        None => {
                            *self.index.get_mut() = Some(MapIndexState::Unsupported);
                        }
                    },
                    _ => {}
                }
            }
        }
    }

    /// Remove the entry at pos, maintaining a Ready side-index by
    /// dropping the removed bucket entry and shifting every later
    /// position down by one (matching the pair Vec's O(N) shift).
    /// The index is discarded when the map shrinks to the linear
    /// threshold or below, or when no usable index exists.
    pub(super) fn remove_at(&mut self, pos: usize) -> Value {
        let key_hash = match &*self.index.borrow() {
            Some(MapIndexState::Ready(_)) => value_equality_hash(&self.pairs[pos].0),
            _ => None,
        };
        let (_, value) = self.pairs.remove(pos);
        if self.pairs.len() <= MAP_INDEX_THRESHOLD {
            *self.index.get_mut() = None;
            return value;
        }
        let mut invalidate = false;
        match self.index.get_mut() {
            Some(MapIndexState::Ready(index)) => {
                if let Some(hash) = key_hash {
                    if let Some(&first) = index.first.get(&hash) {
                        if first == pos {
                            let promoted = match index.extra.get_mut(&hash) {
                                Some(positions) if !positions.is_empty() => {
                                    Some(positions.remove(0))
                                }
                                _ => None,
                            };
                            match promoted {
                                Some(next) => {
                                    index.first.insert(hash, next);
                                    if index
                                        .extra
                                        .get(&hash)
                                        .is_some_and(|positions| positions.is_empty())
                                    {
                                        index.extra.remove(&hash);
                                    }
                                }
                                None => {
                                    index.first.remove(&hash);
                                    index.extra.remove(&hash);
                                }
                            }
                        } else if let Some(positions) = index.extra.get_mut(&hash) {
                            if let Some(i) = positions.iter().position(|&p| p == pos) {
                                positions.remove(i);
                            }
                            if positions.is_empty() {
                                index.extra.remove(&hash);
                            }
                        }
                    }
                    for p in index.first.values_mut() {
                        if *p > pos {
                            *p -= 1;
                        }
                    }
                    for positions in index.extra.values_mut() {
                        for p in positions.iter_mut() {
                            if *p > pos {
                                *p -= 1;
                            }
                        }
                    }
                } else {
                    // Ready implies every stored key is indexable; fall
                    // back to a lazy rebuild if that invariant ever fails.
                    invalidate = true;
                }
            }
            _ => invalidate = true,
        }
        if invalidate {
            *self.index.get_mut() = None;
        }
        value
    }

    pub(super) fn clear(&mut self) {
        self.pairs.clear();
        *self.index.get_mut() = None;
    }

    /// Discard the side-index (see the make_map_mut escape hatch).
    pub(super) fn invalidate_index(&mut self) {
        *self.index.get_mut() = None;
    }
}

impl Deref for MapVal {
    type Target = Vec<(Value, Value)>;

    /// Read-only view of the ordered pairs, so existing pair-slice
    /// consumers (iter/len/get/as_slice on the Rc payload) keep
    /// working unchanged. There is deliberately no DerefMut:
    /// mutable access goes through the maintained mutators or the
    /// index-invalidating make_map_mut hatch in this module.
    fn deref(&self) -> &Self::Target {
        &self.pairs
    }
}


pub const NAN_MAP_KEY_MESSAGE: &str = "cannot use NaN as a map key";

/// Deep scan applied only to map key operations (SPEC 4.8): true iff the
/// value is NaN, or is a list/map containing NaN recursively in any
/// element, key, or value. Strings, bools, none, functions, and builtins
/// are always safe. NaN stored as a map value is fine on its own; it is
/// rejected here only when the whole value is used as a key. Shared
/// containers are visited once, so a shared key cannot blow up.
pub fn contains_nan(value: &Value) -> bool {
    // Cells are safe map keys by identity: their interior (even NaN) is
    // never scanned (SPEC 4.8/10.5). Tasks/channels are opaque safe leaves:
    // state/queues are never scanned (SPEC 4.8, 6.7/10.7). All other
    // non-container values (numbers handled separately) can never contain NaN.
    fn container_ptr(value: &Value) -> Option<usize> {
        match value {
            Value::List(rc) => Some(Rc::as_ptr(rc) as usize),
            Value::Map(rc) => Some(Rc::as_ptr(rc) as usize),
            Value::EnumValue(rc) => Some(Rc::as_ptr(rc) as usize),
            Value::Record(rc) => Some(Rc::as_ptr(rc) as usize),
            _ => None,
        }
    }

    fn for_each_child(
        value: &Value,
        mut visit: impl FnMut(&Value) -> Option<bool>,
    ) -> Option<bool> {
        match value {
            Value::List(items) => {
                for item in items.iter() {
                    if let Some(result) = visit(item) {
                        return Some(result);
                    }
                }
            }
            Value::Map(pairs) => {
                for (key, value) in pairs.iter() {
                    if let Some(result) = visit(key) {
                        return Some(result);
                    }
                    if let Some(result) = visit(value) {
                        return Some(result);
                    }
                }
            }
            Value::EnumValue(ev) => {
                for (_, field) in ev.iter_fields() {
                    if let Some(result) = visit(field) {
                        return Some(result);
                    }
                }
            }
            Value::Record(rec) => {
                for field in rec.fields.iter() {
                    if let Some(result) = visit(field) {
                        return Some(result);
                    }
                }
            }
            _ => {}
        }
        None
    }

    // Fast path for keys whose descendants are all scalar leaves: no
    // cycle/dedupe set is needed, so scalar-only record/enum and flat
    // list/map keys validate without allocating a HashSet. Returning None
    // on a nested tracked container falls back to the seen-set scan below,
    // preserving shared/cyclic traversal behavior.
    fn shallow_scalar_has_nan(value: &Value) -> Option<bool> {
        fn scalar_leaf_has_nan(value: &Value) -> Option<bool> {
            match value {
                Value::Number(n) => Some(n.is_nan()),
                Value::List(_) | Value::Map(_) | Value::EnumValue(_) | Value::Record(_) => None,
                _ => Some(false),
            }
        }
        if let Value::Number(n) = value {
            return Some(n.is_nan());
        }
        if container_ptr(value).is_none() {
            return Some(false);
        }
        match for_each_child(value, |child| match scalar_leaf_has_nan(child) {
            Some(true) => Some(true),
            Some(false) => None,
            None => Some(false),
        }) {
            Some(true) => Some(true),
            Some(false) => None,
            None => Some(false),
        }
    }

    fn scan(value: &Value, seen: &mut HashSet<usize>) -> bool {
        match value {
            Value::Number(n) => n.is_nan(),
            _ => {
                let Some(ptr) = container_ptr(value) else { return false };
                if !seen.insert(ptr) {
                    return false;
                }
                for_each_child(value, |child| scan(child, seen).then_some(true))
                    .unwrap_or(false)
            }
        }
    }

    match shallow_scalar_has_nan(value) {
        Some(has_nan) => has_nan,
        None => scan(value, &mut HashSet::new()),
    }
}

/// Reject a NaN-containing map key with the exact SPEC 4.8 message (kind "value").
pub fn validate_map_key(key: &Value, line: usize) -> crate::error::IResult<()> {
    if contains_nan(key) {
        Err(crate::error::err_kind(line, "value", NAN_MAP_KEY_MESSAGE))
    } else {
        Ok(())
    }
}

pub fn map_get<'a>(pairs: &'a [(Value, Value)], key: &Value) -> Option<&'a Value> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

pub fn map_position(pairs: &[(Value, Value)], key: &Value) -> Option<usize> {
    pairs.iter().position(|(k, _)| k == key)
}

/// Insert or replace in an (already uniquely-owned, via the COW
/// `make_*_mut` helpers) pair list.
pub fn map_insert(pairs: &mut Vec<(Value, Value)>, key: Value, value: Value) {
    if let Some(pos) = map_position(pairs, &key) {
        pairs[pos].1 = value;
    } else {
        pairs.push((key, value));
    }
}

/// Borrowed-string-key lookup: the `&str` analogue of
/// `map_get(pairs, &Value::str(key))` without allocating the temporary
/// string key value.
///
/// Semantics are identical: `Value` equality matches `Str` only against
/// `Str` (by content — see `PartialEq for Value`); every cross-variant
/// comparison is false (`numbers_eq` applies only to `Number`/`Number`),
/// so a non-string map key (number, bool, bytes, ...) can never equal a
/// string name, and only `Value::Str` keys can match. The scan keeps
/// `map_get`'s first-match rule, so duplicate string keys resolve to the
/// first entry exactly as `map_get(pairs, &Value::str(key))` does.
pub fn map_get_str<'a>(pairs: &'a [(Value, Value)], key: &str) -> Option<&'a Value> {
    pairs
        .iter()
        .find(|(k, _)| matches!(k, Value::Str(s) if s.as_str() == key))
        .map(|(_, v)| v)
}

/// Borrowed-string-key position: see `map_get_str`.
pub fn map_position_str(pairs: &[(Value, Value)], key: &str) -> Option<usize> {
    pairs
        .iter()
        .position(|(k, _)| matches!(k, Value::Str(s) if s.as_str() == key))
}

/// Insert or replace by borrowed string key: the `&str` analogue
/// of `map_insert(pairs, Value::str(key), value)`. On a hit only the
/// value is replaced — the existing key `Value` stays in place, exactly
/// as `map_insert` leaves it (string keys compare by content, so
/// retaining the existing key payload is unobservable) — and no key
/// allocation happens. A fresh `Value::str(key)` is allocated only when
/// appending a genuinely new key, preserving insertion order.
pub fn map_insert_str(pairs: &mut Vec<(Value, Value)>, key: &str, value: Value) {
    if let Some(pos) = map_position_str(pairs, key) {
        pairs[pos].1 = value;
    } else {
        pairs.push((Value::str(key), value));
    }
}

/// Checked construction fold, in place on the owned input buffer: per
/// pair, deep-NaN-check the key, then fold it into the compacted prefix.
/// Small maps and every fallback in `Value::map` run exactly this, so
/// their behaviour — error kind/message and first-bad-key order, duplicate
/// folding, key retention, ordering — is exact, and no second pair-buffer
/// Vec is allocated.
///
/// In-place mechanics: iteration reads each input pair by index,
/// taking ownership with `mem::replace` (leaving a `Value::None`
/// placeholder), and `w` is the compacted length. A miss writes the
/// taken pair at `pairs[w]` (overwriting the placeholder of an
/// earlier duplicate, or the placeholder just taken when `w == i`);
/// a hit searches the compacted prefix `pairs[..w]` with the same
/// first-match `map_position` rule as `map_insert`, replaces only
/// the value at that position, and drops the taken duplicate pair,
/// retaining the first key object. Slots at or after `w` hold
/// placeholders, so the final `truncate(w)` drops no live pair and
/// nothing leaks or double-drops. The buffer's capacity is retained
/// as-is (no `shrink_to_fit`, which would realloc): after duplicate
/// compaction the map's pair Vec capacity may exceed its length by the
/// number of folded duplicates — at most the input length, since
/// callers such as `OP_MAKE_MAP` reserve the exact pair count.
pub(super) fn map_checked_linear(mut pairs: Vec<(Value, Value)>) -> Result<Value, HostError> {
    let mut w = 0usize;
    for i in 0..pairs.len() {
        let (key, value) =
            std::mem::replace(&mut pairs[i], (Value::None, Value::None));
        if contains_nan(&key) {
            return Err(HostError::value(NAN_MAP_KEY_MESSAGE));
        }
        match map_position(&pairs[..w], &key) {
            Some(pos) => {
                pairs[pos].1 = value;
            }
            None => {
                pairs[w] = (key, value);
                w += 1;
            }
        }
    }
    pairs.truncate(w);
    Ok(Value::Map(Rc::new(MapVal::new(pairs))))
}

/// Indexed construction fold for large, NaN-free inputs (the caller,
/// `Value::map`, performs the NaN check in input order first), in place on
/// the owned input buffer. Indexability is validated for every key on
/// `&pairs` before any mutation, so the `Err` path returns the input pairs
/// untouched and the caller's linear fallback re-reads them. Returns
/// `Err` when any key is not indexable per `value_equality_hash` —
/// host values (descriptor equality / shared-resource identity cannot
/// be hashed provably), maps with duplicate keys (their equality is
/// asymmetric, so no order-insensitive hash is consistent), and
/// anything containing those parts — so the caller falls back to
/// `map_checked_linear` on the same Vec (no second buffer either way).
///
/// When it returns `Ok`, the compacted pairs are exactly the linear
/// fold's:
/// - equal keys hash alike (`value_equality_hash` contract, in either
///   equality direction — same-type numeric pairs hash under their
///   type-tagged numeric hash, while int and float keys are distinct
///   and never match), so every true match sits in the new key's bucket;
/// - candidates for a hash are its compacted indices in insertion
///   order (first index inline, later colliding indices in a side
///   list) and are scanned with the same `existing_key == new_key`
///   test and first-match rule as `map_position`/`map_insert` (hash
///   collisions are skipped by the real `==`, never trusted);
/// - a match replaces only the value: the first key object stays in
///   place (observable for e.g. an `Int(1)` key later duplicated by
///   another `Int(1)`; `Int(1)` and `Float(1.0)` are distinct keys and
///   never match), and a non-match writes at the compacted cursor
///   `w`, preserving first-occurrence order.
///
/// In-place mechanics mirror `map_checked_linear`: each pair is taken
/// by index with `mem::replace` (a `Value::None` placeholder is left
/// behind), the hash index maps to compacted positions in
/// `pairs[..w]`, a hit drops the taken duplicate after replacing the
/// value at its compacted position, and a miss writes the taken pair
/// at `pairs[w]`. The final `truncate(w)` drops only placeholders;
/// capacity is retained exactly as in the linear fold.
pub(super) fn map_fold_indexed(mut pairs: Vec<(Value, Value)>) -> Result<Vec<(Value, Value)>, Vec<(Value, Value)>> {
    let mut hashes: Vec<u64> = Vec::with_capacity(pairs.len());
    for (key, _) in &pairs {
        match value_equality_hash(key) {
            Some(hash) => hashes.push(hash),
            None => return Err(pairs),
        }
    }
    // Temporary index: first compacted index per key hash inline, with
    // a collision side-list only for hashes shared by distinct keys
    // (equal keys share a hash but fold onto the first index, so the
    // side list stays empty in the overwhelmingly common case).
    // Scanning [first, ...collisions] visits candidates in compacted
    // (insertion) order, matching map_position's first-match rule.
    let mut first_index: HashMap<u64, usize> = HashMap::with_capacity(pairs.len());
    let mut collision_index: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut w = 0usize;
    for i in 0..pairs.len() {
        let hash = hashes[i];
        let (key, value) =
            std::mem::replace(&mut pairs[i], (Value::None, Value::None));
        let mut matched: Option<usize> = None;
        if let Some(&first) = first_index.get(&hash) {
            if pairs[first].0 == key {
                matched = Some(first);
            } else if let Some(candidates) = collision_index.get(&hash) {
                for &pos in candidates {
                    if pairs[pos].0 == key {
                        matched = Some(pos);
                        break;
                    }
                }
            }
        }
        match matched {
            Some(pos) => {
                pairs[pos].1 = value;
            }
            None => {
                let pos = w;
                match first_index.entry(hash) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(pos);
                    }
                    std::collections::hash_map::Entry::Occupied(_) => {
                        collision_index.entry(hash).or_default().push(pos);
                    }
                }
                pairs[w] = (key, value);
                w += 1;
            }
        }
    }
    pairs.truncate(w);
    Ok(pairs)
}
