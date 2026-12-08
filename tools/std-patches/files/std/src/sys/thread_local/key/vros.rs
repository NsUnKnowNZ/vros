//! TLS keys from `vros_rt::tls` (a per-thread block found through FS).

pub type Key = usize;

pub fn create(dtor: Option<unsafe extern "C" fn(*mut u8)>) -> Key {
    match vros_rt::tls::create(dtor) {
        Some(key) => key,
        None => rtabort!("out of thread-local keys"),
    }
}

#[inline]
pub unsafe fn set(key: Key, value: *mut u8) {
    vros_rt::tls::set(key, value)
}

#[inline]
pub unsafe fn get(key: Key) -> *mut u8 {
    vros_rt::tls::get(key)
}

pub unsafe fn destroy(key: Key) {
    vros_rt::tls::destroy(key)
}
