//! Names given to imported wire records.
use crate::ir::WireGuid;

#[expect(dead_code, reason = "called by Wave 1 lane A")]
pub(super) fn wire_name(name: &str, _guid: WireGuid) -> &str {
    name
}
