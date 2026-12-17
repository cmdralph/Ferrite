/// Represents the limits of different runtime operations.
#[derive(Debug, Clone, Copy)]
pub struct RuntimeLimits {
    /// Max stack size before an error is thrown.
    stack_size: usize,

    /// Max loop iterations before an error is thrown.
    loop_iteration: u64,

    /// Max backtrace count in exception.
    backtrace_limit: usize,

    /// Max function recursion limit
    recursion: usize,

    // FERRITE: the native stack limit and what depends on it.
    /// Lowest native stack address scripts may reach.
    native_stack: usize,

    /// Max number of alternatives (`|`) in a regular expression.
    regexp_alternatives: usize,

    /// Max nesting of the arrays and objects in a JSON text.
    json_nesting: usize,
}

impl Default for RuntimeLimits {
    #[inline]
    fn default() -> Self {
        Self {
            loop_iteration: u64::MAX,
            recursion: 512,
            backtrace_limit: 50,
            stack_size: 1024 * 10,
            native_stack: 0,
            regexp_alternatives: usize::MAX,
            json_nesting: usize::MAX,
        }
    }
}

impl RuntimeLimits {
    /// Return the loop iteration limit.
    ///
    /// If the limit is exceeded in a loop it will throw an error.
    ///
    /// The limit value [`u64::MAX`] means that there is no limit.
    #[inline]
    #[must_use]
    pub const fn loop_iteration_limit(&self) -> u64 {
        self.loop_iteration
    }

    /// Set the loop iteration limit.
    ///
    /// If the limit is exceeded in a loop it will throw an error.
    ///
    /// Setting the limit to [`u64::MAX`] means that there is no limit.
    #[inline]
    pub fn set_loop_iteration_limit(&mut self, value: u64) {
        self.loop_iteration = value;
    }

    /// Disable loop iteration limit.
    #[inline]
    pub fn disable_loop_iteration_limit(&mut self) {
        self.loop_iteration = u64::MAX;
    }

    /// Get max backtrace limit for an exception.
    ///
    /// Default is 50.
    #[inline]
    #[must_use]
    pub const fn backtrace_limit(&self) -> usize {
        self.backtrace_limit
    }

    /// Set max backtrace limit for an exception.
    #[inline]
    pub fn set_backtrace_limit(&mut self, value: usize) {
        self.backtrace_limit = value;
    }

    /// Get max stack size.
    #[inline]
    #[must_use]
    pub const fn stack_size_limit(&self) -> usize {
        self.stack_size
    }

    /// Set max stack size before an error is thrown.
    #[inline]
    pub fn set_stack_size_limit(&mut self, value: usize) {
        self.stack_size = value;
    }

    /// Get recursion limit.
    #[inline]
    #[must_use]
    pub const fn recursion_limit(&self) -> usize {
        self.recursion
    }

    /// Set recursion limit before an error is thrown.
    #[inline]
    pub fn set_recursion_limit(&mut self, value: usize) {
        self.recursion = value;
    }

    // FERRITE: the accessors below.

    /// Get the native stack limit: the lowest address of the native stack that scripts may
    /// reach, or 0 if there is no limit.
    #[inline]
    #[must_use]
    pub const fn native_stack_limit(&self) -> usize {
        self.native_stack
    }

    /// Set the native stack limit: an address in the stack of the thread that runs scripts.
    ///
    /// Scripts that need more native stack than that, through calls, getters, proxies,
    /// prototype chains or built-ins that recurse over a structure, get a `RangeError`. Enough
    /// stack must remain below the address for everything that runs unchecked: parsing and
    /// compiling source text, regular expressions, the garbage collector and the embedder's own
    /// functions.
    ///
    /// The stack is assumed to grow down. 0, the default, turns the limit off.
    #[inline]
    pub fn set_native_stack_limit(&mut self, address: usize) {
        self.native_stack = address;
    }

    /// Get the limit on the alternatives in a regular expression.
    #[inline]
    #[must_use]
    pub const fn regexp_alternatives_limit(&self) -> usize {
        self.regexp_alternatives
    }

    /// Set how many `|`s the pattern of a regular expression may hold before compiling it is
    /// refused with a `RangeError`: the regular expression compiler recurses once per
    /// alternative.
    #[inline]
    pub fn set_regexp_alternatives_limit(&mut self, value: usize) {
        self.regexp_alternatives = value;
    }

    /// Get the limit on the nesting of a JSON text.
    #[inline]
    #[must_use]
    pub const fn json_nesting_limit(&self) -> usize {
        self.json_nesting
    }

    /// Set how deep the arrays and objects in the text given to `JSON.parse` may nest before it
    /// is refused with a `SyntaxError`: the text is parsed as a script, by recursion.
    /// `serde_json`, which validates it first, refuses more than 127 levels in any case.
    #[inline]
    pub fn set_json_nesting_limit(&mut self, value: usize) {
        self.json_nesting = value;
    }
}

/// FERRITE: the capacity to start a vector with that will hold `len` elements, where a script
/// chooses `len`: an allocation that fails aborts the process.
#[inline]
pub(crate) fn initial_capacity(len: u64) -> usize {
    len.min(1024) as usize
}
