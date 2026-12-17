use crate::bytecompiler::{
    ByteCompiler,
    jump_control::{JumpRecord, JumpRecordKind},
};
use boa_ast::statement::Break;

impl ByteCompiler<'_> {
    /// Compile a [`Break`] `boa_ast` node
    pub(crate) fn compile_break(&mut self, node: Break, _use_expr: bool) {
        // FERRITE: see `jump_record_actions`.
        let target = self.jump_info.iter().rposition(|info| {
            if node.label().is_some() {
                info.label() == node.label()
            } else {
                info.is_loop() || info.is_switch()
            }
        });
        let actions = self.jump_record_actions(target);

        JumpRecord::new(JumpRecordKind::Break, actions).perform_actions(Self::DUMMY_ADDRESS, self);
    }
}
