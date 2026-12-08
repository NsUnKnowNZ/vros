//! QEMU's `isa-debug-exit` device (port 0xF4), used only by test images.

use core::sync::atomic::{AtomicBool, Ordering};

/// QEMU process exit status after [`exit`] with `success = true`.
pub const EXIT_SUCCESS_STATUS: i32 = 33;
/// QEMU process exit status after [`exit`] with `success = false`.
pub const EXIT_FAILURE_STATUS: i32 = 35;

static TEST_IMAGE: AtomicBool = AtomicBool::new(false);

/// Marks this boot as a test image (from the boot configuration). Only then
/// does [`exit`] touch the device port.
pub fn set_test_image(enabled: bool) {
    TEST_IMAGE.store(enabled, Ordering::Relaxed);
}

/// Whether this boot is a test image.
pub fn is_test_image() -> bool {
    TEST_IMAGE.load(Ordering::Relaxed)
}

/// In a test image, asks QEMU to exit with a success or failure status.
/// Otherwise does nothing. The caller should halt afterwards either way.
pub fn exit(success: bool) {
    if !is_test_image() {
        return;
    }
    let code = if success { 0x10 } else { 0x11 };
    // SAFETY: test images run under QEMU with the isa-debug-exit device at port
    // 0xF4; the write has no memory effects in the guest.
    unsafe { crate::arch::outb(0xF4, code) };
}
