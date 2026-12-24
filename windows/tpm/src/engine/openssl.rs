// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What OpenSSL's arithmetic asks of the rest of OpenSSL, which isn't here: memory, errors, locks and random
//! numbers.
//!
//! Its curves come with a table of functions for things that TCG's code does by itself, such as signatures. What
//! those need is called by nobody. It's here so that the program can be put together, and ends the process if that
//! is ever wrong.

use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};
use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr::null_mut;
use std::sync::atomic::{Ordering, compiler_fence};

/// Before each piece of memory is its size, so that it can be wiped when it's given back. Keys were in it.
const HEAD: usize = 16;

fn layout(size: usize) -> Option<Layout> {
    Layout::from_size_align(size.checked_add(HEAD)?, HEAD).ok()
}

fn give(size: usize, how: unsafe fn(Layout) -> *mut u8) -> *mut c_void {
    let Some(layout) = layout(size).filter(|_| size != 0) else { return null_mut() };
    // SAFETY: the layout has at least the head's size. If there is memory, the head is in it and aligned.
    unsafe {
        let start = how(layout);
        if start.is_null() {
            return null_mut();
        }
        start.cast::<usize>().write(size);
        start.add(HEAD).cast()
    }
}

fn take_back(memory: *mut c_void) {
    if memory.is_null() {
        return;
    }
    // SAFETY: it came from `give`, as all memory of OpenSSL's does, so the size is before it, and it is as long as
    // that says. Whoever gives it back doesn't use it any more.
    unsafe {
        let start = memory.cast::<u8>().sub(HEAD);
        let size = start.cast::<usize>().read();
        wipe(memory.cast(), size);
        dealloc(start, layout(size).expect("it had one"));
    }
}

/// # Safety
/// There have to be `size` bytes at `at`, for the caller to write.
unsafe fn wipe(at: *mut u8, size: usize) {
    // SAFETY: as the caller says.
    unsafe { at.write_bytes(0, size) };
    // The compiler would leave it out before memory is given back.
    // SAFETY: the pointer is only looked at.
    unsafe { std::arch::asm!("/* {} */", in(reg) at, options(nostack, preserves_flags)) };
    compiler_fence(Ordering::SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_malloc(size: usize, _file: *const c_char, _line: c_int) -> *mut c_void {
    give(size, alloc)
}

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_zalloc(size: usize, _file: *const c_char, _line: c_int) -> *mut c_void {
    give(size, alloc_zeroed)
}

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_secure_zalloc(size: usize, _file: *const c_char, _line: c_int) -> *mut c_void {
    give(size, alloc_zeroed)
}

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_free(memory: *mut c_void, _file: *const c_char, _line: c_int) {
    take_back(memory);
}

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_clear_free(memory: *mut c_void, _size: usize, _file: *const c_char, _line: c_int) {
    take_back(memory);
}

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_secure_clear_free(
    memory: *mut c_void,
    _size: usize,
    _file: *const c_char,
    _line: c_int,
) {
    take_back(memory);
}

#[unsafe(no_mangle)]
extern "C" fn OPENSSL_cleanse(at: *mut c_void, size: usize) {
    if !at.is_null() {
        // SAFETY: the caller has `size` bytes there.
        unsafe { wipe(at.cast(), size) };
    }
}

// Nobody reads OpenSSL's errors: each function says itself whether it worked.

#[unsafe(no_mangle)]
extern "C" fn ERR_new() {}

#[unsafe(no_mangle)]
extern "C" fn ERR_set_debug(_file: *const c_char, _line: c_int, _function: *const c_char) {}

/// It takes more arguments in C, which the caller puts away itself.
#[unsafe(no_mangle)]
extern "C" fn ERR_set_error(_library: c_int, _reason: c_int, _format: *const c_char) {}

#[unsafe(no_mangle)]
extern "C" fn ERR_set_mark() -> c_int {
    1
}

#[unsafe(no_mangle)]
extern "C" fn ERR_pop_to_mark() -> c_int {
    1
}

// One thread runs the TPM, so its locks are always free.

static LOCK: u8 = 0;

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_THREAD_lock_new() -> *mut c_void {
    (&raw const LOCK).cast_mut().cast()
}

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_THREAD_lock_free(_lock: *mut c_void) {}

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_THREAD_read_lock(_lock: *mut c_void) -> c_int {
    1
}

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_THREAD_write_lock(_lock: *mut c_void) -> c_int {
    1
}

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_THREAD_unlock(_lock: *mut c_void) -> c_int {
    1
}

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_THREAD_get_current_id() -> c_uint {
    1
}

#[unsafe(no_mangle)]
extern "C" fn CRYPTO_THREAD_compare_id(one: c_uint, other: c_uint) -> c_int {
    (one == other).into()
}

fn random(into: *mut u8, size: usize) -> c_int {
    if size != 0 {
        // SAFETY: the caller has `size` bytes there.
        super::platform::random(unsafe { std::slice::from_raw_parts_mut(into, size) });
    }
    1
}

#[unsafe(no_mangle)]
extern "C" fn RAND_bytes_ex(_library: *mut c_void, into: *mut u8, size: usize, _strength: c_uint) -> c_int {
    random(into, size)
}

#[unsafe(no_mangle)]
extern "C" fn RAND_priv_bytes_ex(
    _library: *mut c_void,
    into: *mut u8,
    size: usize,
    _strength: c_uint,
) -> c_int {
    random(into, size)
}

unsafe extern "C" {
    safe fn EC_GFp_mont_method() -> *const c_void;
}

/// OpenSSL has faster arithmetic for NIST's curves, whose time depends more on the numbers.
#[unsafe(no_mangle)]
extern "C" fn EC_GFp_nist_method() -> *const c_void {
    EC_GFp_mont_method()
}

#[unsafe(no_mangle)]
extern "C" fn OPENSSL_die(what: *const c_char, _file: *const c_char, _line: c_int) -> ! {
    // SAFETY: it is a text in OpenSSL's code.
    let what = unsafe { CStr::from_ptr(what) };
    eprintln!("guesthouse-tpm: OpenSSL stops: {}", what.to_string_lossy());
    std::process::abort()
}

macro_rules! called_by_nobody {
    ($($name:ident)*) => {$(
        #[unsafe(no_mangle)]
        extern "C" fn $name() -> ! {
            eprintln!(concat!("guesthouse-tpm: OpenSSL needs ", stringify!($name), ", which isn't there"));
            std::process::abort()
        }
    )*};
}

called_by_nobody! {
    BIO_printf CRYPTO_get_ex_data CRYPTO_set_ex_data CRYPTO_strdup
    EC_GROUP_new_by_curve_name_ex EC_POINT_oct2point
    EVP_DigestFinal_ex EVP_DigestInit_ex EVP_DigestUpdate EVP_MD_CTX_free EVP_MD_CTX_new EVP_MD_fetch EVP_MD_free
    EVP_Q_digest
    OPENSSL_strcasecmp OSSL_PARAM_BLD_free OSSL_PARAM_BLD_new OSSL_PARAM_BLD_to_param OSSL_PARAM_get_BN
    OSSL_PARAM_get_int OSSL_PARAM_get_utf8_ptr OSSL_PARAM_locate_const
    ossl_ec_curve_name2nid ossl_ec_curve_nid_from_params ossl_ec_encoding_param2id ossl_ec_group_todata
    ossl_ec_key_simple_check_key ossl_ec_key_simple_generate_key ossl_ec_key_simple_generate_public_key
    ossl_ec_key_simple_oct2priv ossl_ec_key_simple_priv2oct ossl_ec_pt_format_param2id
    ossl_ecdh_simple_compute_key ossl_ecdsa_simple_sign_setup ossl_ecdsa_simple_sign_sig
    ossl_ecdsa_simple_verify_sig
}
