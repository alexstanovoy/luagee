//! Error types for `luagee_mlua`.

use std::fmt;
use std::sync::Arc;

use luagee::Limit;
use luagee::LimitsError;
use luagee::LuaError;
use luagee::Vm;

/// Result alias using [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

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
        match self {
            Error::Limit(limit) => Some(*limit),
            Error::MemoryError(_) => Some(Limit::Memory),
            Error::CallbackError { cause, .. } | Error::BadArgument { cause, .. } => cause.limit(),
            _ => None,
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
                if traceback.is_empty() {
                    Error::RuntimeError(message)
                } else {
                    let mut full = message;
                    for frame in traceback {
                        full.push_str("\n\tin ");
                        full.push_str(&frame);
                    }
                    Error::RuntimeError(full)
                }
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
            LuaError::Runtime(thrown) => {
                let msg = match thrown.value {
                    luagee::Value::String(_) => vm
                        .bytes(thrown.value)
                        .map(|b| String::from_utf8_lossy(b).into_owned())
                        .unwrap_or_else(|| "(error object is a string value)".to_owned()),
                    luagee::Value::Number(n) => luagee::number::format(n),
                    luagee::Value::Nil => "nil".to_owned(),
                    other => format!("(error object is a {} value)", other.type_name()),
                };
                Error::RuntimeError(msg)
            }
        }
    }

    /// Converts this error into a `luagee::LuaError` when returning from a host callback.
    ///
    /// Sandbox [`Error::Limit`] errors are propagated as uncatchable [`LuaError::Limit`].
    pub(crate) fn into_lua_error(self, vm: &mut Vm) -> LuaError {
        if let Some(limit) = self.limit() {
            return LuaError::Limit(limit);
        }
        vm.error(self.to_string())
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
