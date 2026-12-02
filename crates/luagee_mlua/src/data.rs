//! Borrow state for type-erased host data with safely owned guards.

use std::any::Any;
use std::any::TypeId;
use std::marker::PhantomData;
use std::ops::Deref;
use std::ops::DerefMut;
use std::sync::Arc;
use std::sync::Mutex;

type SharedData = Arc<Box<dyn Any + Send + Sync>>;

enum Slot {
    Occupied(SharedData),
    Writing,
    Empty,
}

pub(crate) struct DataInUse;

impl Slot {
    fn take(&mut self) -> Result<Option<SharedData>, DataInUse> {
        match self {
            Self::Empty => return Ok(None),
            Self::Occupied(data) if Arc::strong_count(data) == 1 => {}
            _ => return Err(DataInUse),
        }
        let Self::Occupied(data) = std::mem::replace(self, Self::Empty) else {
            unreachable!("occupied data slot was just checked");
        };
        Ok(Some(data))
    }
}

pub(crate) struct DataSlot {
    type_id: TypeId,
    slot: Mutex<Slot>,
}

impl DataSlot {
    pub(crate) fn retained_bytes<T>() -> usize {
        // The VM accounts for its Arc handle separately. Count both Arc allocations and
        // the erased box containing T.
        std::mem::size_of::<Self>()
            + std::mem::size_of::<Box<dyn Any + Send + Sync>>()
            + 4 * std::mem::size_of::<usize>()
            + std::mem::size_of::<T>()
    }

    pub(crate) fn new<T: Any + Send + Sync>(data: T) -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            slot: Mutex::new(Slot::Occupied(Arc::new(Box::new(data)))),
        }
    }

    pub(crate) fn is<T: Any>(&self) -> bool {
        self.type_id == TypeId::of::<T>()
    }

    pub(crate) fn is_empty(&self) -> bool {
        let slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        matches!(*slot, Slot::Empty)
    }

    // The guards own the allocation they expose. Only the calling API supplies the lifetime,
    // tying the public borrow to its userdata or Lua handle.
    pub(crate) fn read<'a, T: Any>(&self) -> Result<Option<DataRef<'a, T>>, DataInUse> {
        let slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        match &*slot {
            Slot::Occupied(data) => Ok(Some(DataRef {
                data: Arc::clone(data),
                marker: PhantomData,
            })),
            Slot::Writing => Err(DataInUse),
            Slot::Empty => Ok(None),
        }
    }

    pub(crate) fn write<'a, T: Any>(
        self: &Arc<Self>,
    ) -> Result<Option<DataRefMut<'a, T>>, DataInUse> {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let Some(data) = slot.take()? else {
            return Ok(None);
        };
        *slot = Slot::Writing;
        Ok(Some(DataRefMut {
            owner: Arc::clone(self),
            data: Some(data),
            marker: PhantomData,
        }))
    }

    pub(crate) fn take<T: Any>(&self) -> Result<Option<T>, DataInUse> {
        let data = self.slot.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        Ok(data.map(|data| {
            let boxed = Arc::into_inner(data).expect("taken data has no outstanding borrows");
            *boxed
                .downcast::<T>()
                .expect("data type verified before take")
        }))
    }
}

pub(crate) struct DataRef<'a, T> {
    data: SharedData,
    marker: PhantomData<&'a T>,
}

impl<T: Any> Deref for DataRef<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.data
            .downcast_ref()
            .expect("data type verified before borrowing")
    }
}

pub(crate) struct DataRefMut<'a, T> {
    owner: Arc<DataSlot>,
    data: Option<SharedData>,
    marker: PhantomData<&'a mut T>,
}

impl<T: Any> Deref for DataRefMut<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.data
            .as_ref()
            .and_then(|data| data.downcast_ref())
            .expect("data type verified before borrowing")
    }
}

impl<T: Any> DerefMut for DataRefMut<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.data
            .as_mut()
            .and_then(Arc::get_mut)
            .and_then(|data| data.downcast_mut())
            .expect("write borrow is exclusive and has the requested type")
    }
}

impl<T> Drop for DataRefMut<'_, T> {
    fn drop(&mut self) {
        let mut slot = self.owner.slot.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(matches!(*slot, Slot::Writing));
        *slot = Slot::Occupied(self.data.take().expect("write borrow holds the data"));
    }
}
