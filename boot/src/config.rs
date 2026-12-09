//! `\VROS\BOOT.CFG`: optional `key = value` lines.
//!
//! ```text
//! resolution = 1280x800   # framebuffer mode; default keeps the firmware's mode
//! test_exit = true        # test images only: exit QEMU when init exits
//! kernel_tests = true     # test images only: run the kernel test suite first
//! idle_check = true       # test images only: init measures the idle system
//! ```

/// Parsed boot configuration.
#[derive(Debug, Default)]
pub struct Config {
    /// Requested framebuffer resolution.
    pub resolution: Option<(u32, u32)>,
    /// Exit QEMU through `isa-debug-exit` when `init` exits.
    pub test_exit: bool,
    /// Run the kernel test suite before `init`.
    pub kernel_tests: bool,
    /// Ask `init` to measure wake-ups of the idle system.
    pub idle_check: bool,
    /// Ask `init` to report memory each minute (the soak image).
    pub soak: bool,
}

impl Config {
    /// Parses the file; unknown keys and malformed lines are ignored.
    pub fn parse(text: &str) -> Self {
        let mut cfg = Self::default();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match (key.trim(), value.trim()) {
                ("resolution", v) => {
                    cfg.resolution = v
                        .split_once('x')
                        .and_then(|(w, h)| Some((w.trim().parse().ok()?, h.trim().parse().ok()?)));
                }
                ("test_exit", v) => cfg.test_exit = v == "true",
                ("kernel_tests", v) => cfg.kernel_tests = v == "true",
                ("idle_check", v) => cfg.idle_check = v == "true",
                ("soak", v) => cfg.soak = v == "true",
                _ => {}
            }
        }
        cfg
    }
}
