pub fn fill_bytes(bytes: &mut [u8]) {
    if vros_rt::sys::random_get(bytes).is_err() {
        rtabort!("random_get failed")
    }
}
