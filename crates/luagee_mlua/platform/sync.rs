//! Host synchronization for VM ownership.
//!
//! Threaded hosts identify each owner by its standard-library thread ID. Baseline WebAssembly
//! targets have a single thread, so they use a constant owner and never wait on the condition.

pub(crate) use std::sync::Condvar;
pub(crate) use std::sync::Weak;

#[cfg(any(not(target_family = "wasm"), target_feature = "atomics"))]
pub(crate) use std::thread::ThreadId;

#[cfg(any(not(target_family = "wasm"), target_feature = "atomics"))]
pub(crate) fn current_thread_id() -> ThreadId {
    std::thread::current().id()
}

#[cfg(all(target_family = "wasm", not(target_feature = "atomics")))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThreadId;

#[cfg(all(target_family = "wasm", not(target_feature = "atomics")))]
pub(crate) fn current_thread_id() -> ThreadId {
    ThreadId
}
