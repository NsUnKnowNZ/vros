//! `cargo xtask test --m11`: the M11 exit criterion (docs/plans/M11.md
//! step 7).

use super::{Check, Session, accel_label, boot_with, print_report, session_report};
use crate::{Result, build, qemu, root, volume};
use std::time::Duration;

fn lines<'a>(session: &'a Session, text: &str) -> Vec<&'a str> {
    session
        .lines
        .iter()
        .filter(|(_, l)| l.contains(text))
        .map(|(_, l)| l.trim())
        .collect()
}

pub fn run(bless: bool) -> Result<()> {
    let image = build::image(build::Kind::M11, None)?;
    println!("M11 image: {}", image.summary());
    let disk = root().join("build").join("m11-volume.img");
    volume::mkfs(&disk, Some(64))?;
    qemu::set_disks(vec![disk]);
    qemu::set_usb(Some(qemu::Usb { stick: None }));
    let input = super::m6_exit_check(&image, 4, bless);
    qemu::set_disks(Vec::new());
    qemu::set_usb(None);
    let ok = input?;
    let _ = (
        Check {
            name: "",
            ok,
            detail: String::new(),
        },
        accel_label,
        boot_with,
        print_report,
        session_report,
        lines,
    );
    if ok {
        Ok(())
    } else {
        Err("M11 checks FAILED (reports in build/)".into())
    }
}
