//! The bounds on what a script may take.

/// How transcendental math functions (`^`, `math.pow`, `exp`, `log`, `log10`, trigonometric and hyperbolic functions)
/// are evaluated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum MathMode {
    /// Uses the platform's IEEE 754 math routines (opt-in, fastest).
    Native,
    /// Uses pure-Rust portable IEEE 754 algorithms so transcendental results are bit-identical across platforms
    /// (including `wasm32`) (default).
    #[default]
    Deterministic,
}

/// The bounds on what a script may take. Running out of fuel or memory, or loading too much source, ends the call
/// with [`Error::Limit`](crate::Error::Limit), which no `pcall` catches; the other bounds raise Lua's own errors,
/// which scripts may catch (every retry pays fuel).
///
/// The defaults suit a host that calls scripts many times a second: an interpreter runs some 50 to 250 million fuel
/// units a second (allocation-heavy code is the slow end), so a whole tick's budget takes at most 10 to 40 ms; a few
/// hundred source files of several megabytes in all load well inside the source bounds.
///
/// More bounds may be added, so the struct cannot be written out field by field outside this crate: start from
/// [`Limits::DEFAULT`] and change what differs, with the `with_*` methods (they are `const`, so a limit can be a
/// constant) or by assigning the fields.
///
/// ```
/// # use luagee_core as luagee;
/// use luagee::Limits;
///
/// const SMALL: Limits = Limits::DEFAULT.with_memory(8 << 20).with_function_upvalues(120);
/// let mut limits = SMALL;
/// limits.call_depth = 200;
/// assert_eq!(limits.memory, 8 << 20);
/// ```
///
/// Interpreter construction refuses limits that cannot hold an interpreter at all
/// ([`Error::InvalidLimits`](crate::Error::InvalidLimits)): a `memory` below [`Limits::MIN_MEMORY`] and a
/// `string_length` below [`Limits::MIN_STRING_LENGTH`]. Every other value is accepted, and a script meets it as its
/// own bound: `fuel_per_call` of 0 runs out of fuel at once, a `call_depth` of 0 overflows on the first call, a
/// `syntax_depth` of 0 refuses any source. The depths are native stack the host must have (see their fields), so a huge
/// `syntax_depth` or `pattern_depth` is the host's choice of how deep a script may take its stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// Fuel units one call from the host may spend across VM instructions, standard-library work, allocations,
    /// compilation tokens, and incremental GC steps (default: `500_000`).
    pub fuel_per_call: u64,
    /// Fuel units all calls of one host tick may spend across VM instructions, standard-library work, allocations,
    /// compilation tokens, and incremental GC steps, so many small calls cannot add up to a stall
    /// (default: `2_000_000`).
    pub fuel_per_tick: u64,
    /// The bytes one interpreter may hold, as its own accounting counts them (a value, a table slot, a string's bytes),
    /// so that the cap does not depend on the allocator or the platform (default: 256 MiB, `256 << 20`).
    pub memory: usize,
    /// The bytes of the longest string a script may build (`"string length overflow"`; default: 4 MiB, `4 << 20`).
    pub string_length: usize,
    /// The Lua calls that may be running at once (`"stack overflow"`; default: `10_000`). Calls are frames on the
    /// interpreter's heap, never on the Rust stack.
    pub call_depth: u32,
    /// How deeply source may nest (parentheses, blocks, table constructors), which bounds the parser's and the
    /// compiler's recursion (`"chunk has too many syntax levels"`; default: `200`): up to 2 KiB of native stack a
    /// level.
    pub syntax_depth: u32,
    /// How deeply a string pattern's matcher may recurse (optional items, expansions, captures): `"pattern too
    /// complex"` (default: `200`). Some 0.3 KiB of native stack a level.
    pub pattern_depth: u32,
    /// The upvalues one function may capture (`"function at line N has more than M upvalues"`; default: `60`, matching
    /// stock Lua 5.1 and LuaJIT). A byte because that is how wide an upvalue's index is in the bytecode, so no value
    /// can name more than the representation holds (`255` is stock Lua's own hard maximum). Raise it to run scripts
    /// written for a runtime built with a larger limit; each closure then holds up to this many cells, counted as
    /// memory and as fuel like any other closure.
    pub function_upvalues: u8,
    /// The bytes of one module's source (default: 1 MiB, `1 << 20`).
    pub module_size: usize,
    /// The bytes of all the source one interpreter loads (default: 32 MiB, `32 << 20`).
    pub scripts_size: usize,
    /// The modules one interpreter may load (default: `2048`).
    pub module_count: u32,
    /// How transcendental math functions are evaluated ([`MathMode::Deterministic`] by default).
    pub math_mode: MathMode,
}

macro_rules! limit_setters {
    ($( $method:ident ($field:ident : $ty:ty) ),* $(,)?) => {
        $(
            #[doc = concat!("These limits with [`", stringify!($field), "`](Limits::", stringify!($field), ") set.")]
            #[must_use]
            pub const fn $method(mut self, $field: $ty) -> Limits {
                self.$field = $field;
                self
            }
        )*
    };
}

impl Limits {
    limit_setters! {
        with_fuel_per_call(fuel_per_call: u64),
        with_fuel_per_tick(fuel_per_tick: u64),
        with_memory(memory: usize),
        with_string_length(string_length: usize),
        with_call_depth(call_depth: u32),
        with_syntax_depth(syntax_depth: u32),
        with_pattern_depth(pattern_depth: u32),
        with_function_upvalues(function_upvalues: u8),
        with_module_size(module_size: usize),
        with_scripts_size(scripts_size: usize),
        with_module_count(module_count: u32),
        with_math_mode(math_mode: MathMode),
    }
}

impl Limits {
    /// The least `memory`: a new interpreter with the standard library counts some 47,000 bytes (the cap is checked
    /// a quarter over it), and the smallest scripts need about 2,000 more. How much a host's scripts need beyond that
    /// is for the host to say.
    pub const MIN_MEMORY: usize = 64 << 10;
    /// The least `string_length`: the interpreter's own names (the longest, `__metatable`, is 11 bytes) must fit. A
    /// script's error messages are not bounded by it, so even this smallest bound lets a script fail with its own error.
    pub const MIN_STRING_LENGTH: usize = 16;

    /// Whether an interpreter can be made with these limits: the error names the field and the least it may be.
    ///
    /// # Errors
    ///
    /// [`LimitsError`] for a `memory` or `string_length` below its minimum.
    pub const fn validate(&self) -> Result<(), LimitsError> {
        if self.memory < Limits::MIN_MEMORY {
            return Err(LimitsError::Memory {
                given: self.memory,
                minimum: Limits::MIN_MEMORY,
            });
        }
        if self.string_length < Limits::MIN_STRING_LENGTH {
            return Err(LimitsError::StringLength {
                given: self.string_length,
                minimum: Limits::MIN_STRING_LENGTH,
            });
        }
        Ok(())
    }

    /// Default sandbox limits:
    ///
    /// - `fuel_per_call`: `500_000`
    /// - `fuel_per_tick`: `2_000_000`
    /// - `memory`: `256 << 20` (256 MiB)
    /// - `string_length`: `4 << 20` (4 MiB)
    /// - `call_depth`: `10_000`
    /// - `syntax_depth`: `200`
    /// - `pattern_depth`: `200`
    /// - `function_upvalues`: `60`
    /// - `module_size`: `1 << 20` (1 MiB)
    /// - `scripts_size`: `32 << 20` (32 MiB)
    /// - `module_count`: `2048`
    /// - `math_mode`: [`MathMode::Deterministic`]
    pub const DEFAULT: Limits = Limits {
        fuel_per_call: 500_000,
        fuel_per_tick: 2_000_000,
        memory: 256 << 20,
        string_length: 4 << 20,
        call_depth: 10_000,
        syntax_depth: 200,
        pattern_depth: 200,
        function_upvalues: 60,
        module_size: 1 << 20,
        scripts_size: 32 << 20,
        module_count: 2048,
        math_mode: MathMode::Deterministic,
    };
}

/// Why [`Limits`] cannot make an interpreter: a field below the least it may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LimitsError {
    /// `memory` is below [`Limits::MIN_MEMORY`].
    Memory {
        /// What the limits say.
        given: usize,
        /// The least it may be.
        minimum: usize,
    },
    /// `string_length` is below [`Limits::MIN_STRING_LENGTH`].
    StringLength {
        /// What the limits say.
        given: usize,
        /// The least it may be.
        minimum: usize,
    },
}

impl std::fmt::Display for LimitsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LimitsError::Memory { given, minimum } => write!(
                f,
                "memory is {given} bytes, but an interpreter needs at least {minimum}"
            ),
            LimitsError::StringLength { given, minimum } => write!(
                f,
                "string_length is {given} bytes, but an interpreter needs at least {minimum}"
            ),
        }
    }
}

impl std::error::Error for LimitsError {}

impl Default for Limits {
    fn default() -> Self {
        Limits::DEFAULT
    }
}

// A call can use its whole budget within a tick, a string fits in memory, and a module fits in the scripts.
const _: () = assert!(Limits::DEFAULT.fuel_per_call <= Limits::DEFAULT.fuel_per_tick);
const _: () = assert!(Limits::DEFAULT.string_length < Limits::DEFAULT.memory);
const _: () = assert!(Limits::DEFAULT.module_size <= Limits::DEFAULT.scripts_size);
// The defaults are valid ones.
const _: () = assert!(Limits::DEFAULT.validate().is_ok());
