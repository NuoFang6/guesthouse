//! Ownership of a COM IDispatch reference across creation and VARIANT extraction.
//! Kept portable so its reference-counting and failure paths are tested off Windows too.

use std::ffi::c_void;
use std::ptr::NonNull;

pub const VT_DISPATCH: u16 = 9;

/// A VARIANT as COM lays it out: its type, three reserved words, and two pointers' worth of value.
#[repr(C)]
pub struct Variant {
    pub vt: u16,
    pub reserved: [u16; 3],
    pub value: usize,
    pub extra: usize,
}

#[repr(C)]
struct UnknownCalls {
    query_interface: usize,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

/// A non-null owned COM interface reference, released when dropped.
pub struct OwnedDispatch(NonNull<c_void>);

impl Drop for OwnedDispatch {
    fn drop(&mut self) {
        // SAFETY: a reference this program holds; every COM object starts with IUnknown's vtable.
        unsafe { ((**(self.0.as_ptr() as *mut *const UnknownCalls)).release)(self.0.as_ptr()) };
    }
}

impl OwnedDispatch {
    pub fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    /// Takes ownership of a pointer produced by CoCreateInstance only when creation succeeded and
    /// returned a non-null interface pointer. Never constructs or drops a wrapper on failure.
    ///
    /// # Safety
    /// When `ok` is true and `object` is non-null, `object` must be a valid owned COM interface pointer.
    pub unsafe fn from_created(ok: bool, object: *mut c_void) -> Option<Self> {
        ok.then(|| NonNull::new(object)).flatten().map(Self)
    }

    /// Extracts an owned COM interface pointer from a VARIANT, clearing the VARIANT in all cases.
    ///
    /// # Safety
    /// `result` must be an initialized VARIANT whose resources `clear` can release. When `result.vt`
    /// is `VT_DISPATCH` and `result.value` is non-null, `result.value` must be a valid COM pointer.
    pub unsafe fn from_variant(
        mut result: Variant,
        clear: unsafe extern "system" fn(*mut Variant) -> i32,
    ) -> Option<Self> {
        let object = (result.vt == VT_DISPATCH).then(|| NonNull::new(result.value as *mut c_void)).flatten();
        // SAFETY: the object is the variant's, which is cleared here: it gets a reference of its own first.
        unsafe {
            if let Some(ptr) = object {
                ((**(ptr.as_ptr() as *mut *const UnknownCalls)).add_ref)(ptr.as_ptr());
            }
            clear(&mut result);
        }
        object.map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

    const VT_EMPTY: u16 = 0;
    const VT_I4: u16 = 3;

    #[repr(C)]
    struct FakeCom {
        vtable: *const UnknownCalls,
        refs: AtomicI32,
        add_refs: AtomicU32,
        releases: AtomicU32,
    }

    unsafe extern "system" fn fake_add_ref(this: *mut c_void) -> u32 {
        // SAFETY: only called with a live FakeCom pointer in tests.
        let obj = unsafe { &*(this as *const FakeCom) };
        obj.add_refs.fetch_add(1, Ordering::SeqCst);
        (obj.refs.fetch_add(1, Ordering::SeqCst) + 1) as u32
    }

    unsafe extern "system" fn fake_release(this: *mut c_void) -> u32 {
        // SAFETY: only called with a live FakeCom pointer in tests.
        let obj = unsafe { &*(this as *const FakeCom) };
        obj.releases.fetch_add(1, Ordering::SeqCst);
        (obj.refs.fetch_sub(1, Ordering::SeqCst) - 1) as u32
    }

    static FAKE_VTABLE: UnknownCalls =
        UnknownCalls { query_interface: 0, add_ref: fake_add_ref, release: fake_release };

    thread_local! {
        static CLEARS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    unsafe extern "system" fn fake_variant_clear(variant: *mut Variant) -> i32 {
        CLEARS.with(|c| c.set(c.get() + 1));
        // SAFETY: test passes a valid local Variant.
        let v = unsafe { &mut *variant };
        if v.vt == VT_DISPATCH && v.value != 0 {
            // SAFETY: test puts a live FakeCom pointer in VT_DISPATCH variants.
            unsafe { fake_release(v.value as *mut c_void) };
        }
        v.vt = VT_EMPTY;
        v.value = 0;
        0
    }

    fn clear_count() -> u32 {
        CLEARS.with(std::cell::Cell::get)
    }

    fn fake_object(initial_refs: i32) -> FakeCom {
        FakeCom {
            vtable: &FAKE_VTABLE,
            refs: AtomicI32::new(initial_refs),
            add_refs: AtomicU32::new(0),
            releases: AtomicU32::new(0),
        }
    }

    #[test]
    fn creation_failure_never_releases_null_or_foreign_pointer() {
        let mut obj = fake_object(1);
        let raw = (&raw mut obj).cast::<c_void>();
        // Failed call with null pointer must not dereference or drop.
        assert!(unsafe { OwnedDispatch::from_created(false, std::ptr::null_mut()) }.is_none());
        // Failed call that left a foreign pointer in the out-param must not release it.
        assert!(unsafe { OwnedDispatch::from_created(false, raw) }.is_none());
        // Succeeded call with null out-param must not construct a wrapper.
        assert!(unsafe { OwnedDispatch::from_created(true, std::ptr::null_mut()) }.is_none());
        assert_eq!(obj.add_refs.load(Ordering::SeqCst), 0);
        assert_eq!(obj.releases.load(Ordering::SeqCst), 0);
        assert_eq!(obj.refs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn valid_created_dispatch_releases_once_on_drop() {
        let mut obj = fake_object(1);
        let raw = (&raw mut obj).cast::<c_void>();
        {
            let owned = unsafe { OwnedDispatch::from_created(true, raw) }.expect("valid COM object");
            assert_eq!(owned.as_ptr(), raw);
            assert_eq!(obj.releases.load(Ordering::SeqCst), 0);
        }
        assert_eq!(obj.releases.load(Ordering::SeqCst), 1);
        assert_eq!(obj.refs.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn empty_or_non_dispatch_variant_clears_without_addref_or_release() {
        let before = clear_count();
        let mut obj = fake_object(1);
        let raw = (&raw mut obj).cast::<c_void>() as usize;
        // VT_EMPTY with 0
        let empty = Variant { vt: VT_EMPTY, reserved: [0; 3], value: 0, extra: 0 };
        assert!(unsafe { OwnedDispatch::from_variant(empty, fake_variant_clear) }.is_none());
        // Non-dispatch VT_I4 whose value happens to be non-zero (must not be dropped as COM)
        let number = Variant { vt: VT_I4, reserved: [0; 3], value: raw, extra: 0 };
        assert!(unsafe { OwnedDispatch::from_variant(number, fake_variant_clear) }.is_none());
        // VT_DISPATCH with null pointer
        let null_disp = Variant { vt: VT_DISPATCH, reserved: [0; 3], value: 0, extra: 0 };
        assert!(unsafe { OwnedDispatch::from_variant(null_disp, fake_variant_clear) }.is_none());

        assert_eq!(clear_count() - before, 3);
        assert_eq!(obj.add_refs.load(Ordering::SeqCst), 0);
        assert_eq!(obj.releases.load(Ordering::SeqCst), 0);
        assert_eq!(obj.refs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn valid_dispatch_variant_balances_addref_and_release() {
        let before = clear_count();
        let mut obj = fake_object(1);
        let raw = (&raw mut obj).cast::<c_void>();
        let variant = Variant { vt: VT_DISPATCH, reserved: [0; 3], value: raw as usize, extra: 0 };
        {
            let owned = unsafe { OwnedDispatch::from_variant(variant, fake_variant_clear) }
                .expect("dispatch variant");
            assert_eq!(owned.as_ptr(), raw);
            assert_eq!(clear_count() - before, 1);
            // AddRef took our reference before VariantClear released the variant's reference.
            assert_eq!(obj.add_refs.load(Ordering::SeqCst), 1);
            assert_eq!(obj.releases.load(Ordering::SeqCst), 1);
            assert_eq!(obj.refs.load(Ordering::SeqCst), 1);
        }
        assert_eq!(obj.releases.load(Ordering::SeqCst), 2);
        assert_eq!(obj.refs.load(Ordering::SeqCst), 0);
    }
}
