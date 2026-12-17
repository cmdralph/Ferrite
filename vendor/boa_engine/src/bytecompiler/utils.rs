use super::{ByteCompiler, Literal, Register};
use crate::{
    js_string,
    vm::{CallFrame, GeneratorResumeKind},
};

impl ByteCompiler<'_> {
    /// Closes an iterator
    ///
    /// This is equivalent to the [`IteratorClose`][iter] and [`AsyncIteratorClose`][async]
    /// operations.
    ///
    /// Iterator Stack:
    ///  - iterator **=>** \<empty\>
    ///
    /// [iter]: https://tc39.es/ecma262/#sec-iteratorclose
    /// [async]: https://tc39.es/ecma262/#sec-asynciteratorclose
    pub(super) fn iterator_close(&mut self, async_: bool) {
        let value = self.register_allocator.alloc();
        let called = self.register_allocator.alloc();
        self.bytecode
            .emit_iterator_return(value.variable(), called.variable());

        // `iterator` didn't have a `return` method, is already done or is not on the iterator stack.
        let early_exit = self.jump_if_false(&called);
        self.register_allocator.dealloc(called);

        if async_ {
            self.bytecode.emit_await(value.variable());
            let resume_kind = self.register_allocator.alloc();
            self.pop_into_register(&resume_kind);
            self.pop_into_register(&value);
            self.generator_next(&value, &resume_kind);
            self.register_allocator.dealloc(resume_kind);
        }

        self.bytecode.emit_is_object(value.variable());
        let skip_throw = self.jump_if_true(&value);

        self.register_allocator.dealloc(value);

        let error_msg = self.get_or_insert_literal(Literal::String(js_string!(
            "inner result was not an object"
        )));
        self.bytecode.emit_throw_new_type_error(error_msg.into());

        self.patch_jump(skip_throw);
        self.patch_jump(early_exit);
    }

    /// FERRITE: the handler of a loop or pattern that an exception or the `return()` of a
    /// generator leaves: closes its iterator and throws the exception, or returns, again.
    ///
    /// Each loop and pattern has one and closes its own iterator, so that the iterators close in
    /// the order of their nesting, between the `finally` blocks around them. (Upstream closes
    /// all iterators of the function at the `yield*` that `return()` interrupts, before any
    /// `finally` block runs, and none at a `yield`.)
    ///
    /// What the iterator throws as it closes replaces a return, but not an exception (steps 4 to
    /// 6 of [`IteratorClose`][iter]).
    ///
    /// [iter]: https://tc39.es/ecma262/#sec-iteratorclose
    pub(super) fn close_iterator_and_rethrow(&mut self, async_: bool) {
        let has_exception = self.register_allocator.alloc();
        let exception = self.register_allocator.alloc();
        let value = self.register_allocator.alloc();
        self.bytecode
            .emit_maybe_exception(has_exception.variable(), exception.variable());
        // The value of the `return()` is in the accumulator, where it must not stay if the
        // iterator throws.
        self.bytecode
            .emit_set_register_from_accumulator(value.variable());
        self.bytecode
            .emit_set_accumulator(CallFrame::undefined_register().variable());

        // The iterator is off the stack when this handler runs.
        self.current_open_iterators_count -= 1;
        let close_handler = self.push_handler();
        self.iterator_close(async_);
        let closed = self.jump();
        self.patch_handler(close_handler);
        self.current_open_iterators_count += 1;

        let throws = self.jump_if_true(&has_exception);
        self.bytecode.emit_re_throw();

        self.patch_jump(closed);
        let returns = self.jump_if_false(&has_exception);
        self.patch_jump(throws);
        self.bytecode.emit_throw(exception.variable());

        self.patch_jump(returns);
        self.bytecode.emit_set_accumulator(value.variable());
        self.bytecode.emit_re_throw();

        self.register_allocator.dealloc(value);
        self.register_allocator.dealloc(exception);
        self.register_allocator.dealloc(has_exception);
    }

    /// Yields from the current generator.
    ///
    /// This is equivalent to the [`Yield ( value )`][yield] operation from the spec.
    ///
    /// stack:
    /// - value **=>** received
    ///
    /// [yield]: https://tc39.es/ecma262/#sec-yield
    pub(super) fn r#yield(&mut self, value: &Register) {
        let resume_kind = self.register_allocator.alloc();

        // 1. Let generatorKind be GetGeneratorKind().
        if self.is_async() {
            // 2. If generatorKind is async, return ? AsyncGeneratorYield(? Await(value)).
            self.bytecode.emit_await(value.variable());
            self.pop_into_register(&resume_kind);
            self.pop_into_register(value);
            self.generator_next(value, &resume_kind);
            self.async_generator_yield(value, &resume_kind);
        } else {
            // 3. Otherwise, return ? GeneratorYield(CreateIterResultObject(value, false)).
            self.bytecode
                .emit_create_iterator_result(value.variable(), false.into());
            self.bytecode.emit_generator_yield(value.variable());
            self.pop_into_register(&resume_kind);
            self.pop_into_register(value);
        }

        self.generator_next(value, &resume_kind);
        self.register_allocator.dealloc(resume_kind);
    }

    /// Yields from the current async generator.
    ///
    /// This is equivalent to the [`AsyncGeneratorYield ( value )`][async_yield] operation from the spec.
    ///
    /// stack:
    /// - value **=>** `resume_kind`, received
    ///
    /// [async_yield]: https://tc39.es/ecma262/#sec-asyncgeneratoryield
    pub(super) fn async_generator_yield(&mut self, value: &Register, resume_kind: &Register) {
        self.bytecode.emit_async_generator_yield(value.variable());
        self.pop_into_register(resume_kind);
        self.pop_into_register(value);

        let non_return_resume =
            self.jump_if_not_resume_kind(GeneratorResumeKind::Return, resume_kind);

        self.bytecode.emit_await(value.variable());
        self.pop_into_register(resume_kind);
        self.pop_into_register(value);

        let non_normal_resume =
            self.jump_if_not_resume_kind(GeneratorResumeKind::Normal, resume_kind);

        self.emit_resume_kind(GeneratorResumeKind::Return, resume_kind);

        self.patch_jump(non_normal_resume);
        self.patch_jump(non_return_resume);
    }
}
