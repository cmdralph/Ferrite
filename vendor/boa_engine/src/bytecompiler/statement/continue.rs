use crate::bytecompiler::{
    ByteCompiler,
    jump_control::{JumpControlInfo, JumpRecord, JumpRecordKind},
};
use boa_ast::statement::Continue;

impl ByteCompiler<'_> {
    #[allow(clippy::unnecessary_wraps)]
    pub(crate) fn compile_continue(&mut self, node: Continue, _use_expr: bool) {
        // FERRITE: see `jump_record_actions`. In `a: b: for (;;) continue a;` only the inner
        // label is the loop's own; the loop is the first one after the outer label. (Upstream
        // jumps to the label, which starts the loop again.)
        let target = if node.label().is_some() {
            let labelled = self
                .jump_info
                .iter()
                .rposition(|info| info.label() == node.label());
            labelled.and_then(|labelled| {
                let mut inside = self.jump_info.iter().skip(labelled);
                Some(labelled + inside.position(JumpControlInfo::is_loop)?)
            })
        } else {
            self.jump_info.iter().rposition(JumpControlInfo::is_loop)
        };
        let actions = self.jump_record_actions(target);

        JumpRecord::new(JumpRecordKind::Continue, actions)
            .perform_actions(Self::DUMMY_ADDRESS, self);
    }
}
