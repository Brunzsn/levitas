//! Channel/snapshot helpers shared by the core integration-test binaries.

use levitas_core::{ChannelShared, TransferSnapshot, Value};
use std::sync::Arc;

pub fn chan(id: u64, capacity: usize) -> Arc<ChannelShared> {
    Arc::new(ChannelShared::new_with_capacity(id, capacity))
}

pub fn snap(value: &Value) -> TransferSnapshot {
    TransferSnapshot::from_value(value).expect("snapshot builds")
}

pub fn materialize(snapshot: &TransferSnapshot) -> Value {
    snapshot
        .materialize_default()
        .expect("materialize received snapshot")
}
