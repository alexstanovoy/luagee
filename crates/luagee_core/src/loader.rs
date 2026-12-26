//! Where `require`, `loadfile`, and `dofile` get source: a loader the host gives, and a folder loader confined to its root.

use std::borrow::Cow;

use crate::ModuleName;

/// A module supplied by a [`Loader`]. Static source can be shared without allocating a copy.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ModuleSource<'a> {
    /// Lua source bytes.
    Source(Cow<'a, [u8]>),
}

/// Extracts the underlying Lua source bytes from a [`ModuleSource`].
#[doc(hidden)]
#[must_use]
pub fn module_source_bytes(source: ModuleSource<'_>) -> Cow<'_, [u8]> {
    match source {
        ModuleSource::Source(bytes) => bytes,
    }
}

/// The host's source of modules for `require`, `loadfile`, and `dofile`. The interpreter hands it a [`ModuleName`] (checked to
/// name nothing outside a folder) and runs the bytes it returns; `None` is "module not found". A closure taking a
/// `&ModuleName` is a loader.
pub trait Loader: Send {
    /// The source of a module, or `None` when there is none.
    fn load(&mut self, module: &ModuleName) -> Option<Vec<u8>>;

    /// Loads a module for the interpreter. By default this wraps the owned bytes from [`Self::load`].
    fn load_source(&mut self, module: &ModuleName) -> Option<ModuleSource<'static>> {
        self.load(module)
            .map(|bytes| ModuleSource::Source(Cow::Owned(bytes)))
    }
}

impl<F: FnMut(&ModuleName) -> Option<Vec<u8>> + Send> Loader for F {
    fn load(&mut self, module: &ModuleName) -> Option<Vec<u8>> {
        self(module)
    }
}

#[cfg(feature = "fs")]
mod folder;
#[cfg(feature = "fs")]
pub use folder::FolderLoader;
