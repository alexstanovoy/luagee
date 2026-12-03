//! Rust formatting backend for `src/varargs.c` (`lua_pushvfstring`, `lua_pushfstring`, `luaL_error`).
//!
//! All `luagee_fmt_begin` / `luagee_fmt_append_*` entry points are non-unwinding `extern "C"` functions so
//! `varargs.c` always executes `va_end(argp)` cleanly and passes ownership of the builder back to
//! `luagee_fmt_finish`, which frees the temporary buffer before pushing the Lua string or unwinding on error.

use core::ffi::{c_char, c_double, c_int, c_void};

use luagee::{Limit, LuaError, Vm};

use crate::api::{lua_State, lua_pushlstring, lua_tolstring};
use crate::state::{cstr_bytes, raise_vm_error, state_ref};

enum FmtError {
    StringOverflow,
    Memory,
}

struct FmtBuilder {
    buf: Vec<u8>,
    max_len: usize,
    ceiling: usize,
    base_mem: usize,
    gc_tried: bool,
    err: Option<FmtError>,
}

impl FmtBuilder {
    fn append_slice(&mut self, L: *mut lua_State, slice: &[u8]) -> c_int {
        if self.err.is_some() {
            return 1;
        }
        if slice.is_empty() {
            return 0;
        }
        let Some(new_len) = self.buf.len().checked_add(slice.len()) else {
            self.err = Some(FmtError::StringOverflow);
            return 1;
        };
        if new_len > isize::MAX as usize || new_len > self.max_len {
            self.err = Some(FmtError::StringOverflow);
            return 1;
        }
        // Account both the transient formatting buffer and the final interned string against `Limits::memory`
        // BEFORE growing host RAM.
        let need = self.base_mem.saturating_add(new_len.saturating_mul(2));
        if need > self.ceiling {
            if !self.gc_tried {
                self.gc_tried = true;
                // SAFETY: `L` is the live `lua_State *` passed into `lua_pushvfstring`/`lua_pushfstring`/`luaL_error`.
                if let Some((_, shared)) = unsafe { state_ref(L) } {
                    shared.prune_str_cstrs();
                    let _ = shared.with_vm_host(Vm::gc_collect_without_finalizers);
                    shared.prune_str_cstrs();
                    self.base_mem = shared
                        .with_vm_ref(Vm::memory)
                        .saturating_add(shared.capi_memory_used());
                }
            }
            let recheck = self.base_mem.saturating_add(new_len.saturating_mul(2));
            if recheck > self.ceiling {
                self.err = Some(FmtError::Memory);
                return 1;
            }
        }
        self.buf.extend_from_slice(slice);
        0
    }
}

/// Internal formatting helper invoked by `src/varargs.c` to begin building a formatted Lua string.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. The returned pointer must be consumed once by
/// [`luagee_fmt_finish`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_fmt_begin(L: *mut lua_State) -> *mut c_void {
    // SAFETY: Caller passes a valid `lua_State *` (or null).
    let Some((_, shared)) = (unsafe { state_ref(L) }) else {
        return core::ptr::null_mut();
    };
    let (max_len, cap, vm_mem) = shared.with_vm_ref(|vm| {
        let lim = vm.limits();
        (lim.string_length, lim.memory, vm.memory())
    });
    let base_mem = vm_mem.saturating_add(shared.capi_memory_used());
    let ceiling = cap.saturating_add(cap / 4);
    let builder = Box::new(FmtBuilder {
        buf: Vec::new(),
        max_len,
        ceiling,
        base_mem,
        gc_tried: false,
        err: None,
    });
    Box::into_raw(builder).cast::<c_void>()
}

/// Internal formatting helper appending `len` raw bytes from `s` into `ctx`.
///
/// # Safety
///
/// `L` must be null or a live `lua_State`. `ctx` must be null or a live builder from [`luagee_fmt_begin`].
/// If `len > 0` and `s` is non-null, `s` must point to at least `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_fmt_append_bytes(
    L: *mut lua_State,
    ctx: *mut c_void,
    s: *const c_char,
    len: usize,
) -> c_int {
    if ctx.is_null() {
        return 1;
    }
    // SAFETY: `ctx` was created by `luagee_fmt_begin` and is exclusively accessed synchronously here.
    let builder = unsafe { &mut *ctx.cast::<FmtBuilder>() };
    if len == 0 || s.is_null() {
        return c_int::from(builder.err.is_some());
    }
    if len > isize::MAX as usize {
        builder.err = Some(FmtError::StringOverflow);
        return 1;
    }
    // SAFETY: Checked `len > 0`, `len <= isize::MAX`, and `!s.is_null()`.
    let slice = unsafe { core::slice::from_raw_parts(s.cast::<u8>(), len) };
    builder.append_slice(L, slice)
}

/// Internal formatting helper appending a NUL-terminated C string `s` (or `"(null)"`) into `ctx`.
///
/// # Safety
///
/// `L` must be null or a live `lua_State`. `ctx` must be null or a live builder from [`luagee_fmt_begin`].
/// If `s` is non-null, it must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_fmt_append_cstr(
    L: *mut lua_State,
    ctx: *mut c_void,
    s: *const c_char,
) -> c_int {
    if ctx.is_null() {
        return 1;
    }
    // SAFETY: `ctx` was created by `luagee_fmt_begin` and is exclusively accessed synchronously here.
    let builder = unsafe { &mut *ctx.cast::<FmtBuilder>() };
    // SAFETY: Caller passes null or a valid NUL-terminated C string.
    let bytes = unsafe { cstr_bytes(s) }.unwrap_or(b"(null)");
    builder.append_slice(L, bytes)
}

/// Internal formatting helper appending one character byte (`%c`) into `ctx`.
///
/// # Safety
///
/// `L` must be null or a live `lua_State`. `ctx` must be null or a live builder from [`luagee_fmt_begin`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_fmt_append_char(
    L: *mut lua_State,
    ctx: *mut c_void,
    ch: c_int,
) -> c_int {
    if ctx.is_null() {
        return 1;
    }
    // SAFETY: `ctx` was created by `luagee_fmt_begin`.
    let builder = unsafe { &mut *ctx.cast::<FmtBuilder>() };
    let ch_byte = ch as u8;
    if ch_byte == 0 {
        // Matches Lua 5.1's `luaO_pushvfstring` (`char buff[2] = {(char)c, '\0'}; pushstr(L, buff);`)
        // which calls `luaS_new` (`strlen(buff) == 0`) and appends nothing for a NUL byte.
        return c_int::from(builder.err.is_some());
    }
    let byte = [ch_byte];
    builder.append_slice(L, &byte)
}

/// Internal formatting helper appending a signed decimal integer (`%d`) into `ctx`.
///
/// # Safety
///
/// `L` must be null or a live `lua_State`. `ctx` must be null or a live builder from [`luagee_fmt_begin`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_fmt_append_int(
    L: *mut lua_State,
    ctx: *mut c_void,
    n: c_int,
) -> c_int {
    if ctx.is_null() {
        return 1;
    }
    // SAFETY: `ctx` was created by `luagee_fmt_begin`.
    let builder = unsafe { &mut *ctx.cast::<FmtBuilder>() };
    let text = n.to_string();
    builder.append_slice(L, text.as_bytes())
}

/// Internal formatting helper appending a Lua number (`%f`) formatted via `luagee::number::format` into `ctx`.
///
/// # Safety
///
/// `L` must be null or a live `lua_State`. `ctx` must be null or a live builder from [`luagee_fmt_begin`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_fmt_append_number(
    L: *mut lua_State,
    ctx: *mut c_void,
    n: c_double,
) -> c_int {
    if ctx.is_null() {
        return 1;
    }
    // SAFETY: `ctx` was created by `luagee_fmt_begin`.
    let builder = unsafe { &mut *ctx.cast::<FmtBuilder>() };
    let text = luagee::number::format(n);
    builder.append_slice(L, text.as_bytes())
}

/// Internal formatting helper appending a pointer (`%p`) into `ctx`.
///
/// # Safety
///
/// `L` must be null or a live `lua_State`. `ctx` must be null or a live builder from [`luagee_fmt_begin`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_fmt_append_ptr(
    L: *mut lua_State,
    ctx: *mut c_void,
    p: *const c_void,
) -> c_int {
    if ctx.is_null() {
        return 1;
    }
    // SAFETY: `ctx` was created by `luagee_fmt_begin`.
    let builder = unsafe { &mut *ctx.cast::<FmtBuilder>() };
    if p.is_null() {
        builder.append_slice(L, b"(nil)")
    } else {
        let text = format!("0x{:x}", p as usize);
        builder.append_slice(L, text.as_bytes())
    }
}

/// Internal formatting helper finalizing `ctx`, pushing the Lua string onto `L`'s stack (or raising an error).
///
/// # Safety
///
/// `L` must be null or a live `lua_State`. `ctx` must be null or a live builder created by [`luagee_fmt_begin`] and
/// not previously finalized.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn luagee_fmt_finish(
    L: *mut lua_State,
    ctx: *mut c_void,
) -> *const c_char {
    if ctx.is_null() {
        return core::ptr::null();
    }
    // SAFETY: `ctx` was allocated by `Box::into_raw` in `luagee_fmt_begin` and is consumed exactly once here,
    // ensuring the temporary buffer is freed BEFORE any unwind can occur.
    let builder = unsafe { Box::from_raw(ctx.cast::<FmtBuilder>()) };
    let FmtBuilder { buf, err, .. } = *builder;
    if let Some(fmt_err) = err {
        drop(buf);
        match fmt_err {
            FmtError::StringOverflow => {
                // SAFETY: `L` is live (checked in `luagee_fmt_begin`).
                if let Some((_, shared)) = unsafe { state_ref(L) } {
                    let vm_err = shared
                        .with_vm_host(|vm| Err::<(), _>(vm.error("string length overflow")))
                        .unwrap_err();
                    raise_vm_error(L, vm_err);
                }
                return core::ptr::null();
            }
            FmtError::Memory => {
                raise_vm_error(L, LuaError::Limit(Limit::Memory));
            }
        }
    }
    // SAFETY: Pushes formatted bytes onto `L`'s stack and returns the NUL-terminated C pointer.
    unsafe {
        lua_pushlstring(L, buf.as_ptr().cast::<c_char>(), buf.len());
        drop(buf);
        lua_tolstring(L, -1, core::ptr::null_mut())
    }
}

#[cfg(luagee_naked_varargs)]
#[allow(improper_ctypes)]
unsafe extern "C-unwind" {
    #[link_name = "luagee_c_pushvfstring"]
    fn luagee_c_pushvfstring_sym();
    /// Formats a Lua 5.1 string (`%%`, `%s`, `%f`, `%p`, `%d`, `%c`), pushes it onto `L`'s stack, and returns a
    /// NUL-terminated pointer to the pushed string.
    ///
    /// # Safety
    ///
    /// `L` must be null or a live `lua_State`. If `fmt` is non-null, it must be a valid NUL-terminated format string
    /// whose specifiers match the variadic arguments.
    #[link_name = "luagee_c_pushfstring"]
    pub fn lua_pushfstring(L: *mut lua_State, fmt: *const c_char, ...) -> *const c_char;
    /// Pushes caller location (`luaL_where(L, 1)`) concatenated with the formatted message and raises a Lua error
    /// via `extern "C-unwind"` (never returns).
    ///
    /// # Safety
    ///
    /// `L` must be a live `lua_State`. If `fmt` is non-null, it must be a valid NUL-terminated format string whose
    /// specifiers match the variadic arguments.
    #[link_name = "luagee_c_lerror"]
    pub fn luaL_error(L: *mut lua_State, fmt: *const c_char, ...) -> c_int;
}

/// Exported ABI trampoline forwarding `lua_pushvfstring` to the C89 variadic shim.
///
/// # Safety
///
/// Invoked through the C ABI matching `const char *lua_pushvfstring(lua_State *L, const char *fmt, va_list argp)`.
#[cfg(luagee_naked_varargs)]
#[unsafe(export_name = "lua_pushvfstring")]
#[unsafe(naked)]
pub unsafe extern "C-unwind" fn __luagee_abi_pushvfstring() {
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    core::arch::naked_asm!("jmp {target}", target = sym luagee_c_pushvfstring_sym);
    #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
    core::arch::naked_asm!("b {target}", target = sym luagee_c_pushvfstring_sym);
    #[cfg(target_arch = "riscv64")]
    core::arch::naked_asm!("tail {target}", target = sym luagee_c_pushvfstring_sym);
}

/// Exported ABI trampoline forwarding `lua_pushfstring` to the C89 variadic shim.
///
/// # Safety
///
/// Invoked through the C ABI matching `const char *lua_pushfstring(lua_State *L, const char *fmt, ...)`.
#[cfg(luagee_naked_varargs)]
#[unsafe(export_name = "lua_pushfstring")]
#[unsafe(naked)]
pub unsafe extern "C-unwind" fn __luagee_abi_pushfstring() {
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    core::arch::naked_asm!("jmp {target}", target = sym lua_pushfstring);
    #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
    core::arch::naked_asm!("b {target}", target = sym lua_pushfstring);
    #[cfg(target_arch = "riscv64")]
    core::arch::naked_asm!("tail {target}", target = sym lua_pushfstring);
}

/// Exported ABI trampoline forwarding `luaL_error` to the C89 variadic shim.
///
/// # Safety
///
/// Invoked through the C ABI matching `int luaL_error(lua_State *L, const char *fmt, ...)`.
#[cfg(luagee_naked_varargs)]
#[unsafe(export_name = "luaL_error")]
#[unsafe(naked)]
pub unsafe extern "C-unwind" fn __luagee_abi_lerror() {
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    core::arch::naked_asm!("jmp {target}", target = sym luaL_error);
    #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
    core::arch::naked_asm!("b {target}", target = sym luaL_error);
    #[cfg(target_arch = "riscv64")]
    core::arch::naked_asm!("tail {target}", target = sym luaL_error);
}

#[cfg(not(luagee_naked_varargs))]
#[allow(improper_ctypes)]
unsafe extern "C-unwind" {
    /// Formats a Lua 5.1 string (`%%`, `%s`, `%f`, `%p`, `%d`, `%c`), pushes it onto `L`'s stack, and returns a
    /// NUL-terminated pointer to the pushed string.
    ///
    /// # Safety
    ///
    /// `L` must be null or a live `lua_State`. If `fmt` is non-null, it must be a valid NUL-terminated format string
    /// whose specifiers match the variadic arguments.
    pub fn lua_pushfstring(L: *mut lua_State, fmt: *const c_char, ...) -> *const c_char;
    /// Pushes caller location (`luaL_where(L, 1)`) concatenated with the formatted message and raises a Lua error
    /// via `extern "C-unwind"` (never returns).
    ///
    /// # Safety
    ///
    /// `L` must be a live `lua_State`. If `fmt` is non-null, it must be a valid NUL-terminated format string whose
    /// specifiers match the variadic arguments.
    pub fn luaL_error(L: *mut lua_State, fmt: *const c_char, ...) -> c_int;
}

#[cfg(not(luagee_naked_varargs))]
unsafe extern "C" {
    // Declared opaque solely to force `varargs.o` to be linked into every artifact (`rlib`, `staticlib`, `cdylib`).
    static lua_pushvfstring: u8;
}

#[cfg(not(luagee_naked_varargs))]
#[repr(transparent)]
struct SyncPtr(*const c_void);

#[cfg(not(luagee_naked_varargs))]
// SAFETY: Static function/symbol addresses are immutable process-global pointers.
unsafe impl Sync for SyncPtr {}

// Keep all three C shim entry points live in the linker graph.
#[cfg(not(luagee_naked_varargs))]
#[used]
static VARARGS_ANCHOR: [SyncPtr; 3] = [
    SyncPtr(lua_pushfstring as *const c_void),
    SyncPtr(luaL_error as *const c_void),
    SyncPtr((&raw const lua_pushvfstring).cast::<c_void>()),
];
