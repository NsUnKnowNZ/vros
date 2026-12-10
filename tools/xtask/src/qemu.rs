//! Finding and launching QEMU with OVMF.
//!
//! Overrides: `VROS_QEMU` (binary), `VROS_OVMF_CODE` / `VROS_OVMF_VARS`
//! (firmware), `VROS_ACCEL` (e.g. `tcg`), `VROS_QEMU_CPU` (default `max`),
//! `VROS_QEMU_EXTRA` (more arguments for test runs, such as `-trace`).

use crate::{Result, root};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// Finds QEMU: `VROS_QEMU`, then the usual Windows install locations (MSYS2
/// first, the build CI uses), then `PATH`. The directory it is found in is
/// also where the OVMF firmware is looked for.
fn qemu_binary() -> PathBuf {
    if let Some(path) = std::env::var_os("VROS_QEMU") {
        return path.into();
    }
    let exe = if cfg!(windows) {
        "qemu-system-x86_64.exe"
    } else {
        "qemu-system-x86_64"
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for dir in [
            r"C:\msys64\ucrt64\bin",
            r"C:\msys64\clang64\bin",
            r"C:\msys64\mingw64\bin",
            r"C:\Program Files\qemu",
        ] {
            dirs.push(dir.into());
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.into_iter()
        .map(|d| d.join(exe))
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(exe))
}

/// Locates the OVMF code and variable-store images.
fn firmware() -> Result<(PathBuf, Option<PathBuf>)> {
    if let Some(code) = std::env::var_os("VROS_OVMF_CODE") {
        return Ok((
            code.into(),
            std::env::var_os("VROS_OVMF_VARS").map(PathBuf::from),
        ));
    }
    let mut candidates: Vec<(PathBuf, PathBuf)> = Vec::new();
    // QEMU's own share directory (Windows installer, Homebrew, source builds).
    let qemu = qemu_binary();
    if let Some(dir) = qemu.parent().filter(|d| !d.as_os_str().is_empty()) {
        for share in [dir.join("share"), dir.join("../share/qemu")] {
            candidates.push((
                share.join("edk2-x86_64-code.fd"),
                share.join("edk2-i386-vars.fd"),
            ));
        }
    }
    for (code, vars) in [
        (
            "/usr/share/OVMF/OVMF_CODE_4M.fd",
            "/usr/share/OVMF/OVMF_VARS_4M.fd",
        ),
        (
            "/usr/share/OVMF/OVMF_CODE.fd",
            "/usr/share/OVMF/OVMF_VARS.fd",
        ),
        (
            "/usr/share/edk2/x64/OVMF_CODE.4m.fd",
            "/usr/share/edk2/x64/OVMF_VARS.4m.fd",
        ),
        (
            "/usr/share/edk2/ovmf/OVMF_CODE.fd",
            "/usr/share/edk2/ovmf/OVMF_VARS.fd",
        ),
        (
            "/usr/share/qemu/edk2-x86_64-code.fd",
            "/usr/share/qemu/edk2-i386-vars.fd",
        ),
        (
            r"C:\Program Files\qemu\share\edk2-x86_64-code.fd",
            r"C:\Program Files\qemu\share\edk2-i386-vars.fd",
        ),
    ] {
        candidates.push((code.into(), vars.into()));
    }
    candidates
        .into_iter()
        .find(|(code, _)| code.exists())
        .map(|(code, vars)| {
            let vars = vars.exists().then_some(vars);
            (code, vars)
        })
        .ok_or_else(|| {
            format!(
                "OVMF firmware not found (QEMU: {}); install it or set VROS_OVMF_CODE (see docs/DEV_SETUP.md)",
                qemu.display()
            )
        })
}

fn accelerators() -> Vec<String> {
    if let Ok(accel) = std::env::var("VROS_ACCEL") {
        return vec![accel];
    }
    if cfg!(windows) {
        // TCG by default: on an AMD Ryzen 7 8700G with Windows build 26300 and
        // QEMU 10.1.0, WHPX crashed inside OVMF ("Failed to emulate MMIO
        // access") with every CPU and irqchip setting tried. QEMU's fallback
        // to TCG only covers WHPX failing to start, not failing at run time.
        // Opt in with VROS_ACCEL=whpx.
        vec!["tcg".into()]
    } else if Path::new("/dev/kvm").exists() {
        vec!["kvm".into(), "tcg".into()]
    } else {
        vec!["tcg".into()]
    }
}

/// Whether timing targets should be enforced (hardware acceleration in use).
pub fn accelerated() -> bool {
    accelerators().first().is_some_and(|a| a != "tcg")
}

static KEEP_VARS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// From now on, boots keep the firmware's variables (`build/ovmf-vars.fd`)
/// from the boot before: the bootloader counts failed starts of a
/// generation there (docs/plans/M15.md). `fresh` starts from the
/// firmware's own empty store first.
pub fn keep_firmware_vars(fresh: bool) {
    if fresh {
        let _ = std::fs::remove_file(root().join("build").join("ovmf-vars.fd"));
    }
    KEEP_VARS.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Back to a fresh copy of the firmware's variables at each boot.
pub fn fresh_firmware_vars() {
    KEEP_VARS.store(false, std::sync::atomic::Ordering::Relaxed);
}

static DISKS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Sets the writable disks the next machines get (the first is where
/// `fs` looks for the root volume first).
pub fn set_disks(paths: Vec<PathBuf>) {
    if let Ok(mut d) = DISKS.lock() {
        *d = paths;
    }
}

static AUDIO: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Gives the next test machines a sound card whose output goes nowhere
/// (`on`), or none: for long runs, where a WAV file would grow by 11 MiB
/// a minute.
pub fn set_audio_silent(on: bool) {
    if let Ok(mut a) = AUDIO.lock() {
        *a = on.then(|| "none,id=snd0".to_string());
    }
}

/// Gives the next test machines a sound card whose output goes to `wav`
/// (48 kHz, 16-bit, stereo), or none.
pub fn set_audio_wav(wav: Option<&Path>) {
    if let Ok(mut a) = AUDIO.lock() {
        *a = wav.map(|w| {
            format!(
                "wav,id=snd0,path={},out.frequency=48000,out.channels=2,out.format=s16",
                w.display()
            )
        });
    }
}

/// The `-audiodev` for the machine: the test's, or for people the host's
/// sound (`VROS_AUDIO` names a QEMU audio driver; `dsound` on Windows,
/// none elsewhere by default).
fn audiodev(interactive: bool) -> Option<String> {
    if !interactive {
        return AUDIO.lock().ok().and_then(|a| a.clone());
    }
    let driver = std::env::var("VROS_AUDIO")
        .unwrap_or_else(|_| if cfg!(windows) { "dsound" } else { "none" }.to_string());
    Some(format!("{driver},id=snd0"))
}

/// Whether this QEMU's `hda-duplex` has the `use-timer` property (QEMU 11
/// removed it, keeping only the timer).
fn hda_has_use_timer() -> bool {
    static HAS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS.get_or_init(|| {
        Command::new(qemu_binary())
            .args(["-device", "hda-duplex,help"])
            .stdin(Stdio::null())
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout).contains("use-timer")
                    || String::from_utf8_lossy(&o.stderr).contains("use-timer")
            })
            .unwrap_or(false)
    })
}

/// The window `cargo xtask run` opens: `VROS_DISPLAY` if set, else GTK
/// with the keyboard grabbed while the pointer is over the window. Without
/// the grab the host keeps the Windows/Super key combinations VROS uses
/// (on Windows 11 `Win+W` opens Widgets, so `Super+W` never closed a
/// window); QEMU's GTK window hooks the keyboard only while grabbed.
/// `None` (QEMU's default) when this QEMU has no GTK display.
fn interactive_display() -> Option<String> {
    if let Ok(d) = std::env::var("VROS_DISPLAY") {
        return Some(d);
    }
    let help = Command::new(qemu_binary())
        .args(["-display", "help"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let gtk = String::from_utf8_lossy(&help.stdout)
        .lines()
        .any(|l| l.trim() == "gtk");
    gtk.then(|| "gtk,grab-on-hover=on".to_string())
}

/// A USB machine (docs/plans/M11.md): an xHCI controller with a hub
/// holding a keyboard and a tablet in place of the virtio input devices,
/// and `stick` (a raw image) as a drive QMP can plug in as `usb-storage`
/// (`device_add usb-storage,bus=xhci.0,port=2,drive=stick,id=stick`).
#[derive(Clone)]
pub struct Usb {
    pub stick: Option<PathBuf>,
}

static USB: std::sync::Mutex<Option<Usb>> = std::sync::Mutex::new(None);

/// Makes the next test machines USB machines, or not.
pub fn set_usb(usb: Option<Usb>) {
    if let Ok(mut u) = USB.lock() {
        *u = usb;
    }
}

fn usb() -> Option<Usb> {
    USB.lock().ok().and_then(|u| u.clone())
}

/// The output's preferred size (EDID), when not 1920x1080.
static RESOLUTION: std::sync::Mutex<Option<(u32, u32)>> = std::sync::Mutex::new(None);

/// Makes the next machines' output `size` (`None`: 1920x1080).
pub fn set_resolution(size: Option<(u32, u32)>) {
    if let Ok(mut r) = RESOLUTION.lock() {
        *r = size;
    }
}

fn resolution() -> (u32, u32) {
    RESOLUTION
        .lock()
        .ok()
        .and_then(|r| *r)
        .unwrap_or((1920, 1080))
}

/// Two outputs (docs/plans/M12.md): virtio-gpu with `max_outputs=2`, and
/// QEMU's VNC server on head 1 at this TCP port for `crate::vnc::resize`.
static OUTPUTS: std::sync::Mutex<Option<u16>> = std::sync::Mutex::new(None);

/// Makes the next test machines have a second output, or not; returns the
/// VNC port of head 1.
pub fn set_two_outputs(on: bool) -> Option<u16> {
    let port = on.then(|| {
        // A free port from 5900 + 100 on (VNC display numbers count from 5900).
        (100u16..400)
            .map(|n| 5900 + n)
            .find(|&p| std::net::TcpListener::bind(("127.0.0.1", p)).is_ok())
            .unwrap_or(6000)
    });
    if let Ok(mut o) = OUTPUTS.lock() {
        *o = port;
    }
    port
}

/// Head 1's VNC port, when the machine has two outputs.
pub fn vnc_port() -> Option<u16> {
    OUTPUTS.lock().ok().and_then(|o| *o)
}

fn disks() -> Vec<PathBuf> {
    DISKS.lock().map(|d| d.clone()).unwrap_or_default()
}

/// How QEMU should present the machine.
pub enum Mode {
    /// A window, for people.
    Interactive,
    /// Headless, debug-exit device present, QMP on `qmp`, and serial on a TCP
    /// server at `serial` that QEMU waits on before starting the machine (more
    /// dependable than stdio pipes on Windows, and nothing is lost before the
    /// harness connects).
    Test { qmp: u16, serial: u16, smp: u32 },
}

/// Starts QEMU on `image`; also returns the command line, for reports.
pub fn spawn(image: &Path, mode: &Mode) -> Result<(Child, String)> {
    let (code, vars) = firmware()?;
    let mut cmd = Command::new(qemu_binary());
    // Interrupt remapping (intremap=on) needs the split irqchip under KVM.
    cmd.args([
        "-machine",
        "q35,kernel-irqchip=split",
        "-m",
        "2G",
        "-nodefaults",
        "-no-reboot",
        // The display (docs/plans/M5.md): virtio-gpu with a VGA side, so
        // the firmware still gives the boot console a linear framebuffer
        // until `display` takes the output over; 1920×1080 is the mode it
        // reports as preferred.
        "-vga",
        "none",
    ]);
    match (vnc_port(), mode) {
        // A second output, enabled when the harness's VNC client reports a
        // window size for it (crate::vnc).
        (Some(port), Mode::Test { .. }) => {
            cmd.args([
                "-device",
                "virtio-vga,id=video0,max_outputs=2,xres=1920,yres=1080,disable-legacy=on,iommu_platform=on",
                "-vnc",
            ])
            .arg(format!("127.0.0.1:{},display=video0,head=1", port - 5900));
        }
        _ => {
            let (w, h) = resolution();
            cmd.args(["-device"]).arg(format!(
                "virtio-vga,xres={w},yres={h},disable-legacy=on,iommu_platform=on"
            ));
        }
    }
    let smp = match mode {
        Mode::Interactive => 1,
        Mode::Test { smp, .. } => *smp,
    };
    cmd.arg("-smp").arg(smp.to_string());
    // With KVM, an invariant TSC lets QEMU state the TSC and APIC bus rates
    // in CPUID leaf 0x40000010 (vmware-cpuid-freq, on by default), so the
    // kernel need not measure them at boot (M13 step 6).
    let cpu = std::env::var("VROS_QEMU_CPU").unwrap_or_else(|_| {
        if accelerators().first().is_some_and(|a| a == "kvm") {
            "max,+invtsc".into()
        } else {
            "max".into()
        }
    });
    cmd.args(["-cpu", &cpu]);
    for accel in accelerators() {
        cmd.args(["-accel", &accel]);
    }
    cmd.arg("-drive").arg(format!(
        "if=pflash,format=raw,readonly=on,file={}",
        code.display()
    ));
    if let Some(vars) = vars {
        // OVMF writes its variable store; give it a private copy (kept
        // across boots while a test asks for it).
        let copy = root().join("build").join("ovmf-vars.fd");
        if !KEEP_VARS.load(std::sync::atomic::Ordering::Relaxed) || !copy.exists() {
            std::fs::copy(&vars, &copy)
                .map_err(|e| format!("cannot copy {}: {e}", vars.display()))?;
        }
        cmd.arg("-drive")
            .arg(format!("if=pflash,format=raw,file={}", copy.display()));
    }
    cmd.arg("-drive").arg(format!(
        "format=raw,file={},if=ide,snapshot=on",
        image.display()
    ));
    // M4 devices (docs/plans/M4.md): the IOMMU, which every bus-mastering
    // device sits behind (ARCHITECTURE.md §3.3), a virtio-blk data disk of
    // known bytes, a virtio keyboard and a virtio-rng (the M4 image's test
    // driver's device) behind PCI Express root ports (so they can do a
    // function level reset, and devmgr walks bridges).
    // The i8042 is part of q35.
    let (data, _) = crate::disk::data_disk()?;
    cmd.args(["-device", "intel-iommu,intremap=on"]);
    cmd.arg("-drive").arg(format!(
        "if=none,id=data,format=raw,readonly=on,file={}",
        data.display()
    ));
    let usb = usb();
    cmd.args([
        "-device",
        "virtio-blk-pci,drive=data,disable-legacy=on,iommu_platform=on",
        "-device",
        "pcie-root-port,id=rp1,chassis=1,slot=1",
        "-device",
    ]);
    // M11: on a USB machine the keyboard's bus holds the xHCI controller,
    // with a hub on its first port holding a keyboard and a tablet.
    cmd.arg(if usb.is_some() {
        "qemu-xhci,id=xhci,bus=rp1"
    } else {
        "virtio-keyboard-pci,bus=rp1,disable-legacy=on,iommu_platform=on"
    });
    cmd.args([
        "-device",
        "pcie-root-port,id=rp2,chassis=2,slot=2",
        "-device",
        "virtio-rng-pci,bus=rp2,disable-legacy=on,iommu_platform=on",
        // M6: an absolute pointer, on a bus after the keyboard's.
        "-device",
        "pcie-root-port,id=rp3,chassis=3,slot=3",
    ]);
    match &usb {
        None => {
            cmd.args([
                "-device",
                "virtio-tablet-pci,bus=rp3,disable-legacy=on,iommu_platform=on",
            ]);
        }
        Some(u) => {
            cmd.args([
                "-device",
                "usb-hub,bus=xhci.0,port=1,id=hub",
                "-device",
                "usb-kbd,bus=xhci.0,port=1.1,id=usbkbd",
                "-device",
                "usb-tablet,bus=xhci.0,port=1.2,id=usbtablet",
            ]);
            if let Some(stick) = &u.stick {
                cmd.arg("-drive").arg(format!(
                    "if=none,id=stick,format=raw,file={}",
                    stick.display()
                ));
                // Tests plug it in later (QMP `device_add`); a person's
                // run has it in from the start.
                if matches!(mode, Mode::Interactive) {
                    cmd.args([
                        "-device",
                        "usb-storage,bus=xhci.0,port=2,drive=stick,id=stick",
                    ]);
                }
            }
        }
    }
    // M8: writable disks (the root volume, FAT media), when set, behind
    // root ports of their own (buses 4, 5, ...).
    for (i, disk) in disks().iter().enumerate() {
        let port = 4 + i;
        cmd.arg("-drive").arg(format!(
            "if=none,id=disk{port},format=raw,file={}",
            disk.display()
        ));
        cmd.arg("-device").arg(format!(
            "pcie-root-port,id=rp{port},chassis={port},slot={port}"
        ));
        cmd.arg("-device").arg(format!(
            "virtio-blk-pci,drive=disk{port},bus=rp{port},disable-legacy=on,iommu_platform=on"
        ));
    }
    // M9: a network card on QEMU's user networking (the host is 10.0.2.2
    // to the guest), behind a root port after the disks'.
    cmd.args([
        "-netdev",
        "user,id=net0",
        "-device",
        "pcie-root-port,id=rp9,chassis=9,slot=9",
        "-device",
        "virtio-net-pci,netdev=net0,bus=rp9,disable-legacy=on,iommu_platform=on",
    ]);
    // M10: an Intel HDA controller with a duplex codec on the root complex
    // (volume is the audio service's, so the codec's mixer is off). The
    // codec moves samples when the audio backend asks for them
    // (`use-timer=off`) where QEMU still offers that: with its own timer
    // QEMU keeps an 8 KiB buffer between the two and drops it whole when
    // the host stalls for 20 ms (seen in a 10-minute TCG run). Where it
    // must use the timer (QEMU 11), test runs trace those drops
    // (`hda_audio_overrun`) so the harness can tell them from VROS's.
    if let Some(dev) = audiodev(matches!(mode, Mode::Interactive)) {
        cmd.arg("-audiodev").arg(dev);
        let codec = if hda_has_use_timer() {
            "hda-duplex,bus=hda0.0,audiodev=snd0,mixer=off,use-timer=off"
        } else {
            if matches!(mode, Mode::Test { .. }) {
                cmd.args(["-trace", "hda_audio_overrun"]);
            }
            "hda-duplex,bus=hda0.0,audiodev=snd0,mixer=off"
        };
        cmd.args(["-device", "intel-hda,id=hda0", "-device", codec]);
    }
    match mode {
        Mode::Interactive => {
            cmd.args(["-serial", "stdio"]);
            if let Some(d) = interactive_display() {
                cmd.args(["-display", &d]);
            }
            cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit());
        }
        Mode::Test { qmp, serial, .. } => {
            cmd.arg("-serial")
                .arg(format!("tcp:127.0.0.1:{serial},server=on,wait=on"));
            cmd.args([
                "-display",
                "none",
                "-device",
                "isa-debug-exit,iobase=0xf4,iosize=0x04",
            ]);
            cmd.arg("-qmp")
                .arg(format!("tcp:127.0.0.1:{qmp},server=on,wait=off"));
            // Debugging: more QEMU arguments, such as `-trace` patterns
            // (their output lands in the report's QEMU stderr).
            if let Ok(extra) = std::env::var("VROS_QEMU_EXTRA") {
                cmd.args(extra.split_whitespace());
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
        }
    }
    let line = std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let child = cmd
        .spawn()
        .map_err(|e| format!("cannot start QEMU ({}): {e}", qemu_binary().display()))?;
    Ok((child, line))
}

/// Boots `image` in a QEMU window and waits for it to close.
pub fn run_interactive(image: &Path) -> Result<()> {
    let (mut child, _) = spawn(image, &Mode::Interactive)?;
    child.wait().map_err(|e| format!("waiting for QEMU: {e}"))?;
    Ok(())
}
