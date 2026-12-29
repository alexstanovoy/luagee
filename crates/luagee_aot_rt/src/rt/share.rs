//! What the state's owner shares with its coroutines: by plain reference counts, or, with the feature `send`, in a form
//! that lets an interpreter move to another thread. Only one of them uses it at any time.

use std::future::Future;
use std::pin::Pin;

use super::error::R;

#[cfg(not(feature = "send"))]
mod form {
    pub use std::cell::RefCell as Lent;
    pub use std::rc::Rc as Shared;

    /// The code of a coroutine under way.
    pub type Body = super::Pin<Box<dyn super::Future<Output = super::R<usize>>>>;
}

#[cfg(feature = "send")]
mod form {
    use std::ops::{Deref, DerefMut};
    use std::sync::Mutex;
    use std::sync::MutexGuard;

    pub use std::sync::Arc as Shared;

    /// The code of a coroutine under way.
    pub type Body = super::Pin<Box<dyn super::Future<Output = super::R<usize>> + Send>>;

    /// A `RefCell` for a value that changes threads. Nobody waits for it: to find it in use is a mistake.
    pub struct Lent<T>(Mutex<Option<Box<T>>>);

    /// The value, taken out for as long as it is used. A lock's guard could not go to another thread, which a coroutine
    /// that holds one for a moment would then not do either.
    pub struct Loan<'a, T> {
        from: &'a Lent<T>,
        value: Option<Box<T>>,
    }

    impl<T> Lent<T> {
        pub fn new(value: T) -> Lent<T> {
            Lent(Mutex::new(Some(Box::new(value))))
        }

        fn place(&self) -> MutexGuard<'_, Option<Box<T>>> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        #[inline]
        pub fn borrow_mut(&self) -> Loan<'_, T> {
            let value = self.place().take();
            assert!(value.is_some(), "the state is lent to one at a time");
            Loan { from: self, value }
        }

        #[inline]
        pub fn borrow(&self) -> Loan<'_, T> {
            self.borrow_mut()
        }

        pub fn replace(&self, value: T) -> T {
            std::mem::replace(&mut self.borrow_mut(), value)
        }
    }

    impl<T> Drop for Loan<'_, T> {
        #[inline]
        fn drop(&mut self) {
            *self.from.place() = self.value.take();
        }
    }

    impl<T> Deref for Loan<'_, T> {
        type Target = T;

        #[inline(always)]
        fn deref(&self) -> &T {
            self.value.as_deref().expect("given back only when dropped")
        }
    }

    impl<T> DerefMut for Loan<'_, T> {
        #[inline(always)]
        fn deref_mut(&mut self) -> &mut T {
            self.value
                .as_deref_mut()
                .expect("given back only when dropped")
        }
    }
}

pub use form::{Body, Lent, Shared};
