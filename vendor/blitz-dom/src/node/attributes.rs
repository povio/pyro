use std::ops::{Deref, DerefMut};
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use markup5ever::QualName;
use style::properties::PropertyDeclarationBlock;
use style::servo_arc::Arc as ServoArc;
use style::shared_lock::Locked;
use thin_vec::ThinVec;

/// A tag attribute, e.g. `class="test"` in `<div class="test" ...>`.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Debug)]
pub struct Attribute {
    /// The name of the attribute (e.g. the `class` in `<div class="test">`)
    pub name: QualName,
    /// The value of the attribute (e.g. the `"test"` in `<div class="test">`)
    pub value: String,
}

/// pyro: the declaration blocks of an element's presentational
/// hints, which Stylo 0.24 borrows from the element for the length of a
/// cascade (`TElement::synthesize_presentational_hints_for_legacy_attributes`).
pub struct PresentationalHints {
    /// What the element's own attributes map to, one block per declaration.
    pub own: Box<[ServoArc<Locked<PropertyDeclarationBlock>>]>,
    /// A table's `cellpadding`: the padding of its cells, which borrow it.
    pub cells: Box<[ServoArc<Locked<PropertyDeclarationBlock>>]>,
}


#[derive(Default)]
struct AttributesExtra {
    /// pyro: the engine's attributes (by canonical name, `data-pyro-sheet`, ...): those the markup
    /// or tree carried under this document's nonce name (`crate::engine_field`), kept apart from
    /// the element's own: no selector, `attr()`, serialisation or iteration sees them, and the
    /// page's own `data-pyro-*` attributes are ordinary attributes. Only the engine's readers
    /// ([`Attributes::reserved`]) see them.
    reserved: ThinVec<Attribute>,
    /// pyro: the hints these attributes map to, built at the
    /// first cascade that asks and dropped by every write (`set`, `remove`,
    /// `DerefMut`). They depend on the attributes and the element's name
    /// only.
    presentational_hints: OnceLock<Box<PresentationalHints>>,
}

pub struct Attributes {
    inner: ThinVec<Attribute>,
    extra: AtomicPtr<AttributesExtra>,
}

impl Drop for Attributes {
    fn drop(&mut self) {
        let p = *self.extra.get_mut();
        if !p.is_null() {
            // SAFETY: `extra` is only ever populated with `Box::into_raw(Box::new(...))`
            // and we have exclusive `&mut self` in `Drop`.
            unsafe { drop(Box::from_raw(p)) };
        }
    }
}

impl Clone for Attributes {
    /// The copy may belong to another element: it builds its own hints.
    fn clone(&self) -> Self {
        let reserved = self.reserved_slice();
        let extra = if reserved.is_empty() {
            ptr::null_mut()
        } else {
            Box::into_raw(Box::new(AttributesExtra {
                reserved: reserved.iter().cloned().collect(),
                presentational_hints: OnceLock::new(),
            }))
        };
        Self {
            inner: self.inner.clone(),
            extra: AtomicPtr::new(extra),
        }
    }
}

impl std::fmt::Debug for Attributes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attributes").field("inner", &self.inner).finish()
    }
}

impl Attributes {
    pub fn new(inner: Vec<Attribute>) -> Self {
        Self {
            inner: inner.into_iter().collect(),
            extra: AtomicPtr::new(ptr::null_mut()),
        }
    }

    #[inline]
    fn extra(&self) -> Option<&AttributesExtra> {
        let p = self.extra.load(Ordering::Acquire);
        if p.is_null() {
            None
        } else {
            // SAFETY: non-null `extra` points to a valid `AttributesExtra` owned by `self`
            // until `self` is dropped or mutated via `&mut self`.
            Some(unsafe { &*p })
        }
    }

    #[inline]
    fn extra_mut(&mut self) -> Option<&mut AttributesExtra> {
        let p = *self.extra.get_mut();
        if p.is_null() {
            None
        } else {
            // SAFETY: exclusive `&mut self` and non-null `extra`.
            Some(unsafe { &mut *p })
        }
    }

    #[inline]
    fn get_or_init_extra(&self) -> &AttributesExtra {
        if let Some(extra) = self.extra() {
            return extra;
        }
        let new_ptr = Box::into_raw(Box::new(AttributesExtra::default()));
        match self.extra.compare_exchange(ptr::null_mut(), new_ptr, Ordering::AcqRel, Ordering::Acquire) {
            // SAFETY: we just installed `new_ptr` and it remains valid while `&self` is borrowed.
            Ok(_) => unsafe { &*new_ptr },
            Err(existing) => {
                // SAFETY: another thread won the race; drop our unused allocation and use `existing`.
                unsafe {
                    drop(Box::from_raw(new_ptr));
                    &*existing
                }
            }
        }
    }

    #[inline]
    fn get_or_init_extra_mut(&mut self) -> &mut AttributesExtra {
        let p = *self.extra.get_mut();
        if p.is_null() {
            let new_ptr = Box::into_raw(Box::new(AttributesExtra::default()));
            *self.extra.get_mut() = new_ptr;
            // SAFETY: we just allocated `new_ptr` and hold `&mut self`.
            unsafe { &mut *new_ptr }
        } else {
            // SAFETY: non-null `extra` and we hold `&mut self`.
            unsafe { &mut *p }
        }
    }

    /// pyro: whether this element carries any engine reserved/state attributes.
    #[inline]
    pub fn has_reserved(&self) -> bool {
        self.extra().is_some_and(|e| !e.reserved.is_empty())
    }

    /// pyro: the engine's attribute `canonical` (`data-pyro-sheet`, ...), for engine readers only.
    pub fn reserved(&self, canonical: &str) -> Option<&str> {
        self.reserved_slice()
            .iter()
            .find(|a| a.name.ns == markup5ever::ns!() && &*a.name.local == canonical)
            .map(|a| a.value.as_str())
    }

    /// pyro: every attribute as the document's markup or tree carried it, for an embedder that
    /// diffs a tree against the element: its own, then the engine's under the names a document
    /// serialised with `nonce` gives them (`data-pyro-<nonce>-<field>`, `urn:x-pyro:state:<nonce>`;
    /// canonical without a nonce). Never for author-facing paths.
    pub fn wire(&self, nonce: &str) -> Vec<(QualName, String)> {
        let reserved = self.reserved_slice();
        let mut out = Vec::with_capacity(self.inner.len() + reserved.len());
        out.extend(self.inner.iter().map(|a| (a.name.clone(), a.value.clone())));
        for a in reserved {
            let name = if &*a.name.ns == crate::PYRO_STATE_NS {
                let ns = if nonce.is_empty() { crate::PYRO_STATE_NS.to_owned() } else { format!("{}:{nonce}", crate::PYRO_STATE_NS) };
                QualName::new(None, ns.into(), a.name.local.clone())
            } else {
                let local = match a.name.local.strip_prefix("data-pyro-") {
                    Some(field) if !nonce.is_empty() => format!("data-pyro-{nonce}-{field}"),
                    _ => a.name.local.to_string(),
                };
                QualName::new(None, markup5ever::ns!(), local.into())
            };
            out.push((name, a.value.clone()));
        }
        out
    }

    /// pyro: total number of attributes in [`Self::wire`] without allocating.
    #[inline]
    pub fn wire_len(&self) -> usize {
        self.inner.len() + self.reserved_slice().len()
    }

    /// pyro: direct read-only slice of the engine's reserved attributes (never for author-facing paths).
    #[inline]
    pub fn reserved_slice(&self) -> &[Attribute] {
        self.extra().map_or(&[], |e| &e.reserved)
    }

    /// pyro: order-sensitive zero-allocation equality check against a wire-format attribute slice
    /// (same semantics as `self.wire(nonce) == expected`, without allocating).
    pub fn wire_eq_slice(&self, nonce: &str, expected: &[(QualName, String)]) -> bool {
        let reserved = self.reserved_slice();
        if self.inner.len() + reserved.len() != expected.len() {
            return false;
        }
        for (a, (exp_name, exp_val)) in self.inner.iter().zip(expected.iter()) {
            if a.name != *exp_name || a.value != *exp_val {
                return false;
            }
        }
        for (a, (exp_name, exp_val)) in reserved.iter().zip(expected[self.inner.len()..].iter()) {
            if a.value != *exp_val {
                return false;
            }
            if &*a.name.ns == crate::PYRO_STATE_NS {
                if a.name.local != exp_name.local {
                    return false;
                }
                let exp_ns: &str = &exp_name.ns;
                if nonce.is_empty() {
                    if exp_ns != crate::PYRO_STATE_NS {
                        return false;
                    }
                } else {
                    let Some(rest) = exp_ns.strip_prefix(crate::PYRO_STATE_NS) else {
                        return false;
                    };
                    let Some(rest) = rest.strip_prefix(':') else {
                        return false;
                    };
                    if rest != nonce {
                        return false;
                    }
                }
            } else {
                if exp_name.ns != markup5ever::ns!() {
                    return false;
                }
                let exp_local: &str = &exp_name.local;
                match a.name.local.strip_prefix("data-pyro-") {
                    Some(field) if !nonce.is_empty() => {
                        let Some(rest) = exp_local.strip_prefix("data-pyro-") else {
                            return false;
                        };
                        let Some(rest) = rest.strip_prefix(nonce) else {
                            return false;
                        };
                        let Some(rest) = rest.strip_prefix('-') else {
                            return false;
                        };
                        if rest != field {
                            return false;
                        }
                    }
                    _ => {
                        if exp_local != &*a.name.local {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }

    /// pyro: zero-allocation FNV-1a 64-bit hash of the wire-format attributes (same stream as
    /// [`Self::wire`]), useful for O(1) unchanged-attribute fast paths in embedders.
    pub fn wire_hash(&self, nonce: &str) -> u64 {
        const OFFSET: u64 = 0xcbf29ce484222325;
        const PRIME: u64 = 0x100000001b3;
        #[inline]
        fn mix(mut h: u64, bytes: &[u8]) -> u64 {
            for &b in bytes {
                h ^= b as u64;
                h = h.wrapping_mul(PRIME);
            }
            h ^ 0xff
        }
        let mut h = OFFSET;
        for a in &self.inner {
            h = mix(h, a.name.ns.as_bytes());
            h = mix(h, a.name.local.as_bytes());
            h = mix(h, a.value.as_bytes());
        }
        for a in self.reserved_slice() {
            if &*a.name.ns == crate::PYRO_STATE_NS {
                h = mix(h, crate::PYRO_STATE_NS.as_bytes());
                if !nonce.is_empty() {
                    h = mix(h, b":");
                    h = mix(h, nonce.as_bytes());
                }
                h = mix(h, a.name.local.as_bytes());
            } else {
                h = mix(h, b"");
                match a.name.local.strip_prefix("data-pyro-") {
                    Some(field) if !nonce.is_empty() => {
                        h = mix(h, b"data-pyro-");
                        h = mix(h, nonce.as_bytes());
                        h = mix(h, b"-");
                        h = mix(h, field.as_bytes());
                    }
                    _ => {
                        h = mix(h, a.name.local.as_bytes());
                    }
                }
            }
            h = mix(h, a.value.as_bytes());
        }
        h
    }

    /// pyro: the engine's state attribute `local` (`urn:x-pyro:state`: pseudo-class state, the top
    /// layer, shadow markers), kept in the engine's store: no selector (`[*|state]`), `attr()` or
    /// iteration sees it; only the engine's readers and the pseudo-classes it maps to.
    pub fn state(&self, local: &str) -> Option<&str> {
        self.reserved_slice()
            .iter()
            .find(|a| &*a.name.ns == crate::PYRO_STATE_NS && &*a.name.local == local)
            .map(|a| a.value.as_str())
    }

    /// pyro: sets the engine's state attribute `local`.
    pub fn set_state(&mut self, local: &str, value: &str) {
        let reserved = &mut self.get_or_init_extra_mut().reserved;
        match reserved.iter_mut().find(|a| &*a.name.ns == crate::PYRO_STATE_NS && &*a.name.local == local) {
            Some(a) => value.clone_into(&mut a.value),
            None => reserved.push(Attribute {
                name: QualName::new(None, crate::PYRO_STATE_NS.into(), local.into()),
                value: value.to_owned(),
            }),
        }
    }

    /// pyro: removes the engine's state attribute `local`.
    pub fn remove_state(&mut self, local: &str) -> Option<Attribute> {
        let extra = self.extra_mut()?;
        let idx = extra.reserved.iter().position(|a| &*a.name.ns == crate::PYRO_STATE_NS && &*a.name.local == local)?;
        Some(extra.reserved.remove(idx))
    }

    /// pyro: sets the engine's attribute `canonical` (never one of the element's own).
    pub fn set_reserved(&mut self, canonical: &str, value: &str) {
        let reserved = &mut self.get_or_init_extra_mut().reserved;
        match reserved.iter_mut().find(|a| a.name.ns == markup5ever::ns!() && &*a.name.local == canonical) {
            Some(a) => value.clone_into(&mut a.value),
            None => reserved.push(Attribute {
                name: QualName::new(None, markup5ever::ns!(), canonical.into()),
                value: value.to_owned(),
            }),
        }
    }

    /// pyro: removes the engine's attribute `canonical`.
    pub fn remove_reserved(&mut self, canonical: &str) -> Option<Attribute> {
        let extra = self.extra_mut()?;
        let idx = extra.reserved.iter().position(|a| a.name.ns == markup5ever::ns!() && &*a.name.local == canonical)?;
        Some(extra.reserved.remove(idx))
    }

    pub fn get(&mut self, name: &QualName) -> Option<&Attribute> {
        self.inner.iter().find(|attr| attr.name == *name)
    }

    pub fn set(&mut self, name: QualName, value: &str) {
        if let Some(extra) = self.extra_mut() {
            extra.presentational_hints.take();
        }
        let existing_attr = self.inner.iter_mut().find(|a| a.name == name);
        if let Some(existing_attr) = existing_attr {
            existing_attr.value.clear();
            existing_attr.value.push_str(value);
        } else {
            self.push(Attribute {
                name: name.clone(),
                value: value.to_string(),
            });
        }
    }

    pub fn remove(&mut self, name: &QualName) -> Option<Attribute> {
        if let Some(extra) = self.extra_mut() {
            extra.presentational_hints.take();
        }
        let idx = self.inner.iter().position(|attr| attr.name == *name);
        idx.map(|idx| self.inner.remove(idx))
    }

    /// pyro: drop the cached presentational hints, for hints that depend on more than the
    /// attributes (an `<mo>`'s text and position, `mathml_operator`).
    pub fn forget_presentational_hints(&mut self) {
        if let Some(extra) = self.extra_mut() {
            extra.presentational_hints.take();
        }
    }

    /// pyro: the cached presentational hints, built by `build`
    /// when no cascade asked since the last write.
    pub fn presentational_hints(&self, build: impl FnOnce() -> PresentationalHints) -> &PresentationalHints {
        self.get_or_init_extra().presentational_hints.get_or_init(|| Box::new(build()))
    }
}

impl Deref for Attributes {
    type Target = ThinVec<Attribute>;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}
impl DerefMut for Attributes {
    fn deref_mut(&mut self) -> &mut Self::Target {
        if let Some(extra) = self.extra_mut() {
            extra.presentational_hints.take();
        }
        &mut self.inner
    }
}

#[cfg(test)]
mod reserved_tests {
    use super::*;

    fn name(local: &str) -> QualName {
        QualName::new(None, markup5ever::ns!(), local.into())
    }

    /// The engine's attributes are never among an element's own (iteration, lookup), and the
    /// element's own `data-pyro-*` attributes are ordinary ones (security review cycles 7 and 8).
    #[test]
    fn reserved_attributes_are_kept_apart() {
        let mut attrs = Attributes::new(vec![
            Attribute { name: name("id"), value: "a".into() },
            Attribute { name: name("data-pyro-theme"), value: "dark".into() },
        ]);
        attrs.set_reserved("data-pyro-sheet", "k");
        attrs.set(name("data-pyro-n"), "forged");
        let visible: Vec<&str> = attrs.iter().map(|a| &*a.name.local).collect();
        assert_eq!(visible, ["id", "data-pyro-theme", "data-pyro-n"]);
        assert_eq!((attrs.reserved("data-pyro-sheet"), attrs.reserved("data-pyro-n")), (Some("k"), None));
        assert_eq!(attrs.remove_reserved("data-pyro-sheet").map(|a| a.value), Some("k".into()));
        assert_eq!(attrs.reserved("data-pyro-sheet"), None);
    }

    #[test]
    fn wire_eq_slice_and_hash_match_wire() {
        let mut attrs = Attributes::new(vec![
            Attribute { name: name("id"), value: "a".into() },
            Attribute { name: name("class"), value: "btn".into() },
        ]);
        attrs.set_reserved("data-pyro-sheet", "s1");
        attrs.set_state("hover", "1");
        for nonce in ["", "abc123"] {
            let wire = attrs.wire(nonce);
            assert_eq!(attrs.wire_len(), wire.len());
            assert!(attrs.wire_eq_slice(nonce, &wire));
            assert_eq!(attrs.wire_hash(nonce), attrs.wire_hash(nonce));
            let mut mutated = wire.clone();
            mutated[0].1.push('x');
            assert!(!attrs.wire_eq_slice(nonce, &mutated));
        }
    }
}
