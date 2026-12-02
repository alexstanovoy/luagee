//! Error types for `luagee_mlua`.

use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;

use luagee::Limit;
use luagee::LimitsError;
use luagee::LuaError;
use luagee::PcallOutcome;
use luagee::TableId;
use luagee::Traceback;
use luagee::Value;
use luagee::Vm;

/// Result alias using [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// The protected call handler preserves ordinary Lua tracebacks while returning the original
/// thrown value so Rust can recover typed callback errors by their userdata identity.
pub(crate) struct CallbackErrors {
    pub(crate) metatable: TableId,
    handler: Value,
    trace: Arc<Mutex<Vec<String>>>,
}

impl CallbackErrors {
    pub(crate) fn new(lua: &mut luagee::Lua) -> Result<Self> {
        let trace = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&trace);
        let (metatable, handler) = lua.with_host_op(|vm| {
            let table = vm.new_table()?;
            let display = vm.new_function(
                "rust_error_tostring",
                Arc::new(|vm, args| {
                    let error = vm.arg(args, 0);
                    let Some(error) = vm.userdata_ref::<Error>(error) else {
                        return Err(vm.error("Rust error object expected"));
                    };
                    let text = error.to_string();
                    let string = vm.new_string(text.as_bytes())?;
                    vm.results(&[string])
                }),
            )?;
            vm.raw_set_field(table, b"__tostring", display)?;
            vm.raw_set_field(table, b"__metatable", Value::Boolean(false))?;
            vm.alloc_root(Value::Table(table))?;
            let handler = vm.new_function(
                "rust_error_trace",
                Arc::new(move |vm, args| {
                    let value = vm.arg(args, 0);
                    if vm.userdata_ref::<Error>(value).is_none() {
                        let frames = (0..vm.frame_count().min(16))
                            .filter_map(|level| vm.debug_info_at(level))
                            .map(|info| format!("{}:{}", info.short_src, info.currentline))
                            .collect();
                        *captured.lock().unwrap_or_else(|e| e.into_inner()) = frames;
                    }
                    vm.results(&[value])
                }),
            )?;
            vm.alloc_root(handler)?;
            Ok((table, handler))
        })?;
        Ok(Self {
            metatable,
            handler,
            trace,
        })
    }

    pub(crate) fn call(
        &self,
        lua: &mut luagee::Lua,
        function: Value,
        args: &[Value],
    ) -> Result<Vec<Value>> {
        let reentrant = lua.in_callback();
        let result = with_callback_errors(lua, |vm| {
            match vm.pcall_with_handler(function, args, self.handler)? {
                PcallOutcome::Ok(values) => {
                    if reentrant {
                        // Match Lua::call's cost of moving results back to an active callback.
                        vm.charge_fuel(1 + values.len() as u64 / 8)?;
                    }
                    Ok(values)
                }
                PcallOutcome::Err(error) | PcallOutcome::HandlerErr(error) => {
                    Err(LuaError::runtime(error, Traceback::default(), true))
                }
                _ => Err(vm.error("unrecognized protected call outcome")),
            }
        });
        let trace = std::mem::take(&mut *self.trace.lock().unwrap_or_else(|e| e.into_inner()));
        result.map_err(|error| match error {
            Error::RuntimeError(message) => Error::runtime_with_traceback(message, trace),
            other => other,
        })
    }
}

/// Read a typed error before the core converts it to text. The core still validates and
/// exports the thrown value normally, and any hard limit from that work takes precedence.
pub(crate) fn with_callback_errors<T>(
    lua: &mut luagee::Lua,
    op: impl FnOnce(&mut Vm) -> std::result::Result<T, LuaError>,
) -> Result<T> {
    let mut callback_error = None;
    let (result, _) = lua.with_call_budget(|vm| {
        op(vm).inspect_err(|error| {
            if let LuaError::Runtime(thrown) = error {
                callback_error = vm.userdata_ref::<Error>(thrown.value).cloned();
            }
        })
    });
    result.map_err(|error| match error {
        luagee::Error::Runtime { .. } => {
            callback_error.unwrap_or_else(|| Error::from_luagee(error))
        }
        other => Error::from_luagee(other),
    })
}

/// Errors produced by `luagee_mlua` operations and Lua execution.
#[derive(Clone, Debug)]
pub enum Error {
    /// Syntax error while compiling Lua source.
    SyntaxError {
        /// Diagnostic message from the parser/compiler.
        message: String,
        /// Whether the chunk ended unexpectedly (for REPLs).
        incomplete_input: bool,
    },
    /// Runtime error raised by Lua code or a host operation.
    RuntimeError(String),
    /// Memory allocation limit exceeded (for compatibility with `mlua` match arms).
    MemoryError(String),
    /// Uncatchable sandbox limit exceeded (`FuelPerCall`, `FuelPerTick`, `Memory`, source bounds).
    Limit(Limit),
    /// Failed to convert a Lua value into a Rust type via [`crate::FromLua`].
    FromLuaConversionError {
        /// Source Lua type name.
        from: &'static str,
        /// Target Rust type name.
        to: String,
        /// Optional details explaining why conversion failed.
        message: Option<String>,
    },
    /// Failed to convert a Rust value into a Lua value via [`crate::IntoLua`].
    ToLuaConversionError {
        /// Source Rust type name.
        from: String,
        /// Target Lua type name.
        to: &'static str,
        /// Optional details explaining why conversion failed.
        message: Option<String>,
    },
    /// Attempted to borrow or extract userdata as the wrong Rust type.
    UserDataTypeMismatch,
    /// Attempted to immutably borrow userdata that is already mutably borrowed.
    UserDataBorrowError,
    /// Attempted to mutably borrow userdata that is already borrowed.
    UserDataBorrowMutError,
    /// Attempted to access userdata whose inner value was already taken.
    UserDataDestructed,
    /// Error returned from a Rust callback invoked by Lua.
    CallbackError {
        /// Lua stack traceback at the point of failure.
        traceback: String,
        /// Underlying error returned by the callback.
        cause: Arc<Error>,
    },
    /// An arbitrary external Rust error wrapped for propagation across Lua.
    ExternalError(Arc<dyn std::error::Error + Send + Sync>),
    /// Invalid argument passed to a Rust callback or method.
    BadArgument {
        /// Optional callee name.
        to: Option<String>,
        /// 1-based argument position.
        pos: usize,
        /// Optional argument name.
        name: Option<String>,
        /// Underlying conversion or validation error.
        cause: Arc<Error>,
    },
    /// Attempted to resume a coroutine that is dead or currently running.
    CoroutineUnresumable,
    /// Invalid [`luagee::Limits`] configuration.
    InvalidLimits(LimitsError),
}

impl Error {
    /// Constructs a runtime error from a displayable message.
    pub fn runtime(msg: impl fmt::Display) -> Self {
        Error::RuntimeError(msg.to_string())
    }

    /// Wraps an external Rust error for propagation through Lua callbacks.
    pub fn external<E: std::error::Error + Send + Sync + 'static>(err: E) -> Self {
        Error::ExternalError(Arc::new(err))
    }

    /// Constructs a [`Error::FromLuaConversionError`].
    pub fn from_lua_conversion(
        from: &'static str,
        to: impl Into<String>,
        message: Option<String>,
    ) -> Self {
        Error::FromLuaConversionError {
            from,
            to: to.into(),
            message,
        }
    }

    /// Constructs a [`Error::ToLuaConversionError`].
    pub fn to_lua_conversion(
        from: impl Into<String>,
        to: &'static str,
        message: Option<String>,
    ) -> Self {
        Error::ToLuaConversionError {
            from: from.into(),
            to,
            message,
        }
    }

    /// Extracts an uncatchable [`Limit`] if this error (or a wrapped cause) represents one.
    #[must_use]
    pub fn limit(&self) -> Option<Limit> {
        let mut error = self;
        loop {
            error = match error {
                Error::Limit(limit) => return Some(*limit),
                Error::MemoryError(_) => return Some(Limit::Memory),
                Error::CallbackError { cause, .. } | Error::BadArgument { cause, .. } => cause,
                Error::ExternalError(cause) => cause.downcast_ref::<Self>()?,
                _ => return None,
            };
        }
    }

    pub(crate) fn syntax(message: String) -> Self {
        let incomplete_input = message.ends_with("near '<eof>'");
        Error::SyntaxError {
            message,
            incomplete_input,
        }
    }

    /// Converts a `luagee::Error` into a `luagee_mlua::Error`.
    pub(crate) fn from_luagee(err: luagee::Error) -> Self {
        match err {
            luagee::Error::Syntax { message, .. } => Self::syntax(message),
            luagee::Error::Runtime { message, traceback } => {
                Self::runtime_with_traceback(message, traceback)
            }
            luagee::Error::Limit(limit) => Error::Limit(limit),
            luagee::Error::InvalidLimits(e) => Error::InvalidLimits(e),
            other => Error::RuntimeError(other.to_string()),
        }
    }

    /// Converts a `luagee::LuaError` into a `luagee_mlua::Error` using `vm` for message extraction.
    pub(crate) fn from_lua_error(vm: &Vm, err: LuaError) -> Self {
        if vm.is_retired() {
            return Error::RuntimeError(
                "interpreter retired after a host callback panic".to_owned(),
            );
        }
        match err {
            LuaError::Limit(limit) => Error::Limit(limit),
            LuaError::Runtime(thrown) => Self::from_error_value(vm, thrown.value),
            other => Error::RuntimeError(other.to_string()),
        }
    }

    pub(crate) fn from_error_value(vm: &Vm, value: Value) -> Self {
        if let Some(error) = vm.userdata_ref::<Self>(value) {
            return error.clone();
        }
        let message = match value {
            Value::String(_) => vm
                .bytes(value)
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .unwrap_or_else(|| "(error object is a string value)".to_owned()),
            Value::Number(number) => luagee::number::format(number),
            Value::Nil => "nil".to_owned(),
            other => format!("(error object is a {} value)", other.type_name()),
        };
        Error::RuntimeError(message)
    }

    fn runtime_with_traceback(mut message: String, traceback: Vec<String>) -> Self {
        for frame in traceback {
            message.push_str("\n\tin ");
            message.push_str(&frame);
        }
        Error::RuntimeError(message)
    }

    /// Converts this error into a `luagee::LuaError` when returning from a host callback.
    ///
    /// Sandbox [`Error::Limit`] errors are propagated as uncatchable [`LuaError::Limit`].
    pub(crate) fn into_lua_error(self, vm: &mut Vm, metatable: TableId) -> LuaError {
        if let Some(limit) = self.limit() {
            return LuaError::Limit(limit);
        }
        if let Error::RuntimeError(message) = self {
            return vm.error(message);
        }
        let retained = self.retained_bytes();
        match vm.userdata(self, Some(metatable), retained) {
            Ok(value) => LuaError::runtime(value, Traceback::default(), false),
            Err(error) => error,
        }
    }

    fn retained_bytes(&self) -> usize {
        let mut retained = 0usize;
        let mut error = self;
        loop {
            let (bytes, cause) = match error {
                Error::SyntaxError { message, .. }
                | Error::RuntimeError(message)
                | Error::MemoryError(message) => (message.capacity(), None),
                Error::CallbackError { traceback, cause } => (traceback.capacity(), Some(cause)),
                Error::BadArgument {
                    to, name, cause, ..
                } => (
                    to.as_ref()
                        .map_or(0, String::capacity)
                        .saturating_add(name.as_ref().map_or(0, String::capacity)),
                    Some(cause),
                ),
                Error::ExternalError(external) => (std::mem::size_of_val(external.as_ref()), None),
                Error::FromLuaConversionError {
                    to: detail,
                    message,
                    ..
                }
                | Error::ToLuaConversionError {
                    from: detail,
                    message,
                    ..
                } => (
                    detail
                        .capacity()
                        .saturating_add(message.as_ref().map_or(0, String::capacity)),
                    None,
                ),
                _ => (0, None),
            };
            retained = retained.saturating_add(bytes);
            let Some(cause) = cause else {
                return retained;
            };
            retained = retained.saturating_add(std::mem::size_of::<Error>());
            error = cause;
        }
    }
}

impl From<luagee::Error> for Error {
    fn from(err: luagee::Error) -> Self {
        Error::from_luagee(err)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::SyntaxError { message, .. } => write!(f, "syntax error: {message}"),
            Error::RuntimeError(msg) => write!(f, "{msg}"),
            Error::MemoryError(msg) => write!(f, "memory error: {msg}"),
            Error::Limit(limit) => write!(f, "{limit}"),
            Error::FromLuaConversionError { from, to, message } => {
                write!(f, "error converting Lua {from} to {to}")?;
                if let Some(msg) = message {
                    write!(f, " ({msg})")?;
                }
                Ok(())
            }
            Error::ToLuaConversionError { from, to, message } => {
                write!(f, "error converting {from} to Lua {to}")?;
                if let Some(msg) = message {
                    write!(f, " ({msg})")?;
                }
                Ok(())
            }
            Error::UserDataTypeMismatch => write!(f, "userdata is not of expected type"),
            Error::UserDataBorrowError => write!(f, "error borrowing userdata"),
            Error::UserDataBorrowMutError => write!(f, "error mutably borrowing userdata"),
            Error::UserDataDestructed => write!(f, "userdata has been destructed"),
            Error::CallbackError { traceback, cause } => {
                if traceback.is_empty() {
                    write!(f, "{cause}")
                } else {
                    write!(f, "{cause}\n{traceback}")
                }
            }
            Error::ExternalError(err) => write!(f, "{err}"),
            Error::BadArgument {
                to,
                pos,
                name,
                cause,
            } => {
                write!(f, "bad argument #{pos}")?;
                if let Some(name) = name {
                    write!(f, " ({name})")?;
                }
                if let Some(to) = to {
                    write!(f, " to '{to}'")?;
                }
                write!(f, ": {cause}")
            }
            Error::CoroutineUnresumable => write!(f, "cannot resume non-suspended coroutine"),
            Error::InvalidLimits(err) => write!(f, "invalid limits: {err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::CallbackError { cause, .. } | Error::BadArgument { cause, .. } => {
                Some(cause.as_ref())
            }
            Error::ExternalError(err) => Some(err.as_ref()),
            Error::InvalidLimits(err) => Some(err),
            _ => None,
        }
    }
}
