//! VROS additions to `std::process`.

#![unstable(feature = "vros_ext", issue = "none")]

use crate::process;
use crate::sys::{AsInner, AsInnerMut};
use vros_rt::sys::Handle;

pub impl(self) trait CommandExt {
    /// Starts the program in `account` (a handle with `MANAGE`) instead of
    /// the account this process was given to start programs in. The child
    /// may start programs there too.
    fn account(&mut self, account: Handle) -> &mut process::Command;

    /// Records why the program is started (its provenance record keeps the
    /// first 128 bytes).
    fn reason(&mut self, reason: &str) -> &mut process::Command;
}

impl CommandExt for process::Command {
    fn account(&mut self, account: Handle) -> &mut process::Command {
        self.as_inner_mut().set_account(account);
        self
    }

    fn reason(&mut self, reason: &str) -> &mut process::Command {
        self.as_inner_mut().set_reason(reason);
        self
    }
}

pub impl(self) trait ChildExt {
    /// The process handle (still owned by the `Child`).
    fn process_handle(&self) -> Handle;
}

impl ChildExt for process::Child {
    fn process_handle(&self) -> Handle {
        self.as_inner().handle()
    }
}
