//! Routing the progress of script-initiated fetches (`fetch()`,
//! XMLHttpRequest) to the document's bindings.

use super::*;
use crate::loader::ScriptEvent;
use crate::script::bindings::fetch;

impl Engine {
    /// A script fetch's head, a chunk of its body or its end arrived. The
    /// bindings queue a networking task on the document's event loop for
    /// it; no script runs here, so the order against other tasks holds and
    /// the engine's normal loop runs it. Events of fetches that are gone
    /// (page replaced, fetch aborted) are dropped.
    pub(super) fn script_fetch_event(&mut self, token: u64, event: ScriptEvent) {
        if let Some(runtime) = &self.script {
            fetch::deliver(&runtime.host, token, event);
        }
    }
}
