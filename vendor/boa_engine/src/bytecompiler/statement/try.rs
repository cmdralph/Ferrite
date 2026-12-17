use crate::{
    bytecompiler::{ByteCompiler, Register, ToJsString, jump_control::JumpControlInfoFlags},
    vm::{CallFrame, opcode::BindingOpcode},
};
use boa_ast::{
    Statement, StatementListItem,
    declaration::Binding,
    statement::{Block, Catch, Finally, Try},
};

impl ByteCompiler<'_> {
    /// Compile try statement.
    ///
    /// FERRITE: one form of `finally` for all. Upstream has three, and the one with a `catch`
    /// leaves the exception pending while the block runs: the `return()` of a generator that
    /// waits there throws it, and so does that of any other generator if the block ends with a
    /// jump, and a `catch` inside the block makes it vanish.
    pub(crate) fn compile_try(&mut self, t: &Try, use_expr: bool) {
        let Some(finally) = t.finally() else {
            let try_handler = self.push_handler();
            self.compile_block(t.block(), use_expr);
            let end = self.jump();
            self.patch_handler(try_handler);

            let catch = t.catch().expect("try statement must have either catch or finally");
            let error = self.register_allocator.alloc();
            self.bytecode.emit_exception(error.variable());
            self.compile_catch_stmt(catch, &error, use_expr);
            self.register_allocator.dealloc(error);
            self.patch_jump(end);
            return;
        };

        let finally_re_throw = self.register_allocator.alloc();
        let finally_jump_index = self.register_allocator.alloc();

        self.bytecode.emit_store_true(finally_re_throw.variable());
        self.bytecode.emit_store_zero(finally_jump_index.variable());

        self.push_try_with_finally_control_info(&finally_re_throw, &finally_jump_index, use_expr);

        let mut handler = self.push_handler();
        self.compile_block(t.block(), use_expr);
        self.bytecode.emit_store_false(finally_re_throw.variable());
        let mut completed = vec![self.jump()];

        if let Some(catch) = t.catch() {
            self.patch_handler(handler);
            handler = self.push_handler();
            let error = self.register_allocator.alloc();
            self.bytecode.emit_exception(error.variable());
            self.compile_catch_stmt(catch, &error, use_expr);
            self.register_allocator.dealloc(error);
            self.bytecode.emit_store_false(finally_re_throw.variable());
            completed.push(self.jump());
        }

        // Either an exception to throw again, or the `return()` of a generator, whose value is in
        // the accumulator.
        self.patch_handler(handler);
        let has_exception = self.register_allocator.alloc();
        let exception = self.register_allocator.alloc();
        self.bytecode
            .emit_maybe_exception(has_exception.variable(), exception.variable());
        self.bytecode.emit_store_true(finally_re_throw.variable());

        for jump in completed {
            self.patch_jump(jump);
        }

        let finally_start = self.next_opcode_location();
        self.jump_info
            .last_mut()
            .expect("there should be a try block")
            .flags |= JumpControlInfoFlags::IN_FINALLY;
        self.compile_finally_stmt(finally);

        let do_not_throw_exit = self.jump_if_false(&finally_re_throw);
        let generator_return = self
            .is_generator()
            .then(|| self.jump_if_false(&has_exception));
        self.bytecode.emit_throw(exception.variable());
        if let Some(generator_return) = generator_return {
            self.patch_jump(generator_return);
            self.bytecode.emit_re_throw();
        }
        self.patch_jump(do_not_throw_exit);
        self.register_allocator.dealloc(exception);
        self.register_allocator.dealloc(has_exception);

        self.pop_try_with_finally_control_info(finally_start);
        self.register_allocator.dealloc(finally_re_throw);
        self.register_allocator.dealloc(finally_jump_index);
    }

    pub(crate) fn compile_catch_stmt(&mut self, catch: &Catch, error: &Register, use_expr: bool) {
        let outer_scope = self.push_declarative_scope(Some(catch.scope()));

        if let Some(binding) = catch.parameter() {
            match binding {
                Binding::Identifier(ident) => {
                    let ident = ident.to_js_string(self.interner());
                    self.emit_binding(BindingOpcode::InitLexical, ident, error);
                }
                Binding::Pattern(pattern) => {
                    self.compile_declaration_pattern(pattern, BindingOpcode::InitLexical, error);
                }
            }
        }

        self.compile_catch_finally_block(catch.block(), use_expr);

        self.pop_declarative_scope(outer_scope);
    }

    pub(crate) fn compile_finally_stmt(&mut self, finally: &Finally) {
        // TODO: We could probably remove the Get/SetAccumulatorFromStack if we check that there is no break/continues statements.
        let value = self.register_allocator.alloc();
        self.bytecode
            .emit_set_register_from_accumulator(value.variable());
        // FERRITE: if the block leaves by a jump, it cancels the `return()` of a generator, whose
        // value would be that of the function otherwise.
        self.bytecode
            .emit_set_accumulator(CallFrame::undefined_register().variable());
        self.compile_catch_finally_block(finally.block(), false);
        self.bytecode.emit_set_accumulator(value.variable());
        self.register_allocator.dealloc(value);
    }

    /// Compile a catch or finally block.
    ///
    /// If the block contains a break or continue as the first statement,
    /// the return value is set to undefined.
    /// See the [ECMAScript reference][spec] for more information.
    ///
    /// [spec]: https://tc39.es/ecma262/#sec-try-statement-runtime-semantics-evaluation
    fn compile_catch_finally_block(&mut self, block: &Block, use_expr: bool) {
        let mut b = block;

        while let Some(statement) = b.statement_list().first() {
            match statement {
                StatementListItem::Statement(statement) => match statement.as_ref() {
                    Statement::Break(_) | Statement::Continue(_) => {
                        self.bytecode
                            .emit_set_accumulator(CallFrame::undefined_register().variable());
                        break;
                    }
                    Statement::Block(block) => b = block,
                    _ => break,
                },
                StatementListItem::Declaration(_) => break,
            }
        }

        self.compile_block(block, use_expr);
    }
}
