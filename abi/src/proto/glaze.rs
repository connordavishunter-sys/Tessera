//! glaze's own protocol.

use super::*;

/// glaze's own endpoint. Nothing may be sent to it yet.
pub const PROTOCOL: Protocol = Protocol { name: "glaze", states: &["ready"], labels: &[], rules: &[] };
