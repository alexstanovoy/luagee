//! `luagee`-specific C-API extensions (`luagee_capi.h`): sandbox limits, keys, fuel & memory queries.

use core::ffi::c_int;

use luagee::{Keys, Limits, MathMode, Vm};

use crate::api::lua_State;
use crate::state::{DEFAULT_KEYS, create_state, default_limits, state_ref};
use crate::types::{LUAGEE_MATH_DETERMINISTIC, LUAGEE_MATH_NATIVE, luagee_Keys, luagee_Limits};

const LIMITS_STRUCT_SIZE: u32 = core::mem::size_of::<luagee_Limits>() as u32;

fn limits_to_c(limits: Limits) -> luagee_Limits {
    luagee_Limits {
        struct_size: LIMITS_STRUCT_SIZE,
        fuel_per_call: limits.fuel_per_call,
        fuel_per_tick: limits.fuel_per_tick,
        memory: limits.memory,
        string_length: limits.string_length,
        call_depth: limits.call_depth,
        syntax_depth: limits.syntax_depth,
        pattern_depth: limits.pattern_depth,
        function_upvalues: limits.function_upvalues,
        module_size: limits.module_size,
        scripts_size: limits.scripts_size,
        module_count: limits.module_count,
        math_mode: match limits.math_mode {
            MathMode::Deterministic => LUAGEE_MATH_DETERMINISTIC,
            _ => LUAGEE_MATH_NATIVE,
        },
    }
}

fn limits_from_c(c: &luagee_Limits) -> Option<Limits> {
    if c.struct_size != LIMITS_STRUCT_SIZE {
        return None;
    }
    let math_mode = match c.math_mode {
        LUAGEE_MATH_NATIVE => MathMode::Native,
        LUAGEE_MATH_DETERMINISTIC => MathMode::Deterministic,
        _ => return None,
    };
    Some(
        Limits::DEFAULT
            .with_fuel_per_call(c.fuel_per_call)
            .with_fuel_per_tick(c.fuel_per_tick)
            .with_memory(c.memory)
            .with_string_length(c.string_length)
            .with_call_depth(c.call_depth)
            .with_syntax_depth(c.syntax_depth)
            .with_pattern_depth(c.pattern_depth)
            .with_function_upvalues(c.function_upvalues)
            .with_module_size(c.module_size)
            .with_scripts_size(c.scripts_size)
            .with_module_count(c.module_count)
            .with_math_mode(math_mode),
    )
}

fn keys_from_c(c: &luagee_Keys) -> Keys {
    Keys {
        hash: [c.hash_k0, c.hash_k1],
        random: c.random_seed,
    }
}

/// Populates `out` with [`luagee::Limits::DEFAULT`], [`LUAGEE_MATH_DETERMINISTIC`], and
/// `out->struct_size = size_of::<luagee_Limits>()`. No-op if `out` is null.
///
/// # Safety
///
/// If `out` is non-null, it must be valid for writes of `luagee_Limits`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_default_limits(out: *mut luagee_Limits) {
    if out.is_null() {
        return;
    }
    // SAFETY: Caller guarantees non-null `out` points to a writable `luagee_Limits`.
    unsafe { *out = limits_to_c(default_limits()) };
}

/// Creates a new `lua_State` with explicit limits (`NULL` selects defaults) and SipHash/PRNG keys
/// (`NULL` selects deterministic defaults).
///
/// Returns null if `limits` has a mismatched `struct_size`, invalid fields, or state creation fails.
///
/// # Safety
///
/// If `limits` or `keys` is non-null, it must point to a valid, properly aligned value for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_newstate_with_limits(
    limits: *const luagee_Limits,
    keys: *const luagee_Keys,
) -> *mut lua_State {
    let lim = if limits.is_null() {
        default_limits()
    } else {
        // SAFETY: Caller guarantees non-null `limits` points to a readable `luagee_Limits`.
        let Some(lim) = limits_from_c(unsafe { &*limits }) else {
            return core::ptr::null_mut();
        };
        lim
    };
    let k = if keys.is_null() {
        DEFAULT_KEYS
    } else {
        // SAFETY: Caller guarantees non-null `keys` points to a readable `luagee_Keys`.
        keys_from_c(unsafe { &*keys })
    };
    create_state(lim, k, None, core::ptr::null_mut())
}

/// Validates `limits->struct_size` and updates sandbox limits on a live state.
/// Returns `0` on success or `-1` on invalid arguments/limits.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `limits` is non-null, it must point to a readable
/// `luagee_Limits`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_set_limits(
    L: *mut lua_State,
    limits: *const luagee_Limits,
) -> c_int {
    if limits.is_null() {
        return -1;
    }
    // SAFETY: Caller passes valid `L` and readable `limits`.
    let Some((_, shared)) = (unsafe { state_ref(L) }) else {
        return -1;
    };
    let Some(lim) = limits_from_c(unsafe { &*limits }) else {
        return -1;
    };
    if lim.validate().is_err() {
        return -1;
    }
    if let Some(ok) = shared.with_top_level_lua(|lua| lua.set_limits(lim).is_ok()) {
        if ok { 0 } else { -1 }
    } else if shared.with_vm_host(|vm| vm.set_limits(lim)).is_ok() {
        0
    } else {
        -1
    }
}

/// Copies the state's current sandbox limits into `out` after verifying `out->struct_size`.
/// Returns `0` on success or `-1` on invalid arguments or size mismatch.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `out` is non-null, `out` must be valid for reads and
/// writes of `luagee_Limits` with `out->struct_size` initialized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_get_limits(L: *mut lua_State, out: *mut luagee_Limits) -> c_int {
    if out.is_null() {
        return -1;
    }
    // SAFETY: Caller passes valid `L` and initialized `out` with `out->struct_size == sizeof(luagee_Limits)`.
    if unsafe { (*out).struct_size } != LIMITS_STRUCT_SIZE {
        return -1;
    }
    let Some((_, shared)) = (unsafe { state_ref(L) }) else {
        return -1;
    };
    let lim = shared.with_vm_ref(Vm::limits);
    // SAFETY: Checked `out` is non-null and matches `LIMITS_STRUCT_SIZE`.
    unsafe { *out = limits_to_c(lim) };
    0
}

/// Updates the state's `math.random` seed and re-keys SipHash in place across all live strings and tables.
/// Returns `0` on success or `-1` if `L` or `keys` is null.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer. If `keys` is non-null, it must point to a readable
/// `luagee_Keys`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_set_keys(L: *mut lua_State, keys: *const luagee_Keys) -> c_int {
    if keys.is_null() {
        return -1;
    }
    // SAFETY: Caller passes valid `L` and readable `keys`.
    let Some((_, shared)) = (unsafe { state_ref(L) }) else {
        return -1;
    };
    let k = keys_from_c(unsafe { &*keys });
    if shared.with_top_level_lua(|lua| lua.set_keys(k)).is_none() {
        let _ = shared.with_vm_host(|vm| {
            vm.set_keys(k);
            Ok(())
        });
    }
    0
}

/// Returns the interpreter-accounted heap memory usage in bytes, or `0` if `L` is null.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_memory_used(L: *mut lua_State) -> usize {
    // SAFETY: Caller passes valid `L` (or null).
    let Some((_, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    shared.with_vm_ref(Vm::memory)
}

/// Returns the fuel spent in the current tick (including any in-progress callback), or `0` if `L` is null.
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_fuel_used(L: *mut lua_State) -> u64 {
    // SAFETY: Caller passes valid `L` (or null).
    let Some((_, shared)) = (unsafe { state_ref(L) }) else {
        return 0;
    };
    shared.fuel_used()
}

/// Refills the current tick's fuel budget back to `fuel_per_tick` (equivalent to [`luagee::Lua::begin_tick`]).
///
/// # Safety
///
/// `L` must be null or a valid live `lua_State` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn luagee_reset_tick_fuel(L: *mut lua_State) {
    // SAFETY: Caller passes valid `L` (or null).
    let Some((_, shared)) = (unsafe { state_ref(L) }) else {
        return;
    };
    if shared.with_top_level_lua(luagee::Lua::begin_tick).is_none() {
        let lim = shared.with_vm_ref(Vm::limits);
        let _ = shared.with_vm_host(|vm| vm.set_limits(lim));
    }
}
