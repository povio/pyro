//! Typed per-object extension storage (`ExtensionMap`), used by `PageDom` and
//! `ContextServices` so extracted WebAPI satellite crates can attach their own
//! page-scoped or context-scoped state without creating a dependency cycle back
//! into `pyro-webapi-core`.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::rc::Rc;

use rustc_hash::FxHashMap;

/// Type-erased, `Rc`-backed extension map.
///
/// Each entry is stored as `Rc<dyn Any>` and returned as a cloned `Rc<T>` so
/// the internal `RefCell` borrow is always released before caller code runs
/// (safe across JS re-entry).
#[derive(Default)]
pub struct ExtensionMap {
    map: RefCell<FxHashMap<TypeId, Rc<dyn Any>>>,
}

impl ExtensionMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the stored `Rc<T>` if one has been inserted.
    pub fn get<T: 'static>(&self) -> Option<Rc<T>> {
        let map = self.map.borrow();
        let entry = map.get(&TypeId::of::<T>())?.clone();
        drop(map);
        Rc::downcast::<T>(entry).ok()
    }

    /// Returns the stored `Rc<T>`, inserting `T::default()` if absent.
    pub fn get_or_default<T: 'static + Default>(&self) -> Rc<T> {
        self.get_or_init(T::default)
    }

    /// Returns the stored `Rc<T>`, computing `init()` outside the map borrow if
    /// absent. If `init()` re-entrantly inserted a `T`, the existing entry wins.
    pub fn get_or_init<T: 'static>(&self, init: impl FnOnce() -> T) -> Rc<T> {
        if let Some(existing) = self.get::<T>() {
            return existing;
        }
        let fresh: Rc<T> = Rc::new(init());
        let mut map = self.map.borrow_mut();
        let entry = map.entry(TypeId::of::<T>()).or_insert_with(|| fresh.clone()).clone();
        drop(map);
        Rc::downcast::<T>(entry).expect("ExtensionMap type mismatch")
    }

    /// Removes and returns the stored `Rc<T>`, if present.
    pub fn remove<T: 'static>(&self) -> Option<Rc<T>> {
        let entry = self.map.borrow_mut().remove(&TypeId::of::<T>())?;
        Rc::downcast::<T>(entry).ok()
    }

    /// Drops all stored extensions.
    pub fn clear(&self) {
        let drained: Vec<Rc<dyn Any>> = self.map.borrow_mut().drain().map(|(_, v)| v).collect();
        drop(drained);
    }
}
