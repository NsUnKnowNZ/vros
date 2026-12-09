//! The host display for a second output (docs/plans/M12.md step 1): a
//! minimal RFB client for QEMU's VNC server on virtio-gpu head 1. Its only
//! use is `SetDesktopSize`, which QEMU turns into the head's `ui_info`:
//! a size enables the output (hot-plug), 0×0 disables it.

use crate::Result;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The connection, kept open while QEMU runs.
static CONNECTION: Mutex<Option<TcpStream>> = Mutex::new(None);

fn connect(port: u16) -> Result<TcpStream> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut s = loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => break s,
            Err(e) if Instant::now() >= deadline => {
                return Err(format!(
                    "cannot reach QEMU's VNC server on port {port}: {e}"
                ));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    s.set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| e.to_string())?;
    let io = |e: std::io::Error| format!("VNC handshake: {e}");
    let mut version = [0u8; 12];
    s.read_exact(&mut version).map_err(io)?;
    if &version[..4] != b"RFB " {
        return Err("VNC handshake: not an RFB server".into());
    }
    s.write_all(b"RFB 003.008\n").map_err(io)?;
    let mut n = [0u8; 1];
    s.read_exact(&mut n).map_err(io)?;
    let mut types = vec![0u8; n[0] as usize];
    s.read_exact(&mut types).map_err(io)?;
    if !types.contains(&1) {
        return Err(format!(
            "VNC handshake: no 'None' security type in {types:?}"
        ));
    }
    s.write_all(&[1]).map_err(io)?;
    let mut result = [0u8; 4];
    s.read_exact(&mut result).map_err(io)?;
    if result != [0; 4] {
        return Err("VNC handshake: security refused".into());
    }
    // ClientInit (shared), then ServerInit: size, pixel format, name.
    s.write_all(&[1]).map_err(io)?;
    let mut init = [0u8; 24];
    s.read_exact(&mut init).map_err(io)?;
    let name_len = u32::from_be_bytes([init[20], init[21], init[22], init[23]]) as usize;
    let mut name = vec![0u8; name_len];
    s.read_exact(&mut name).map_err(io)?;
    Ok(s)
}

/// Reports a host window of `width × height` for head 1 (0×0: none).
pub fn resize(port: u16, width: u16, height: u16) -> Result<()> {
    let mut held = CONNECTION.lock().map_err(|_| "VNC lock poisoned")?;
    if held.is_none() {
        *held = Some(connect(port)?);
    }
    let s = held.as_mut().ok_or("no VNC connection")?;
    // SetDesktopSize (251): size, one screen (id 0 at 0,0, flags 0).
    let mut m = vec![251u8, 0];
    m.extend_from_slice(&width.to_be_bytes());
    m.extend_from_slice(&height.to_be_bytes());
    m.extend_from_slice(&[1, 0]);
    m.extend_from_slice(&0u32.to_be_bytes());
    m.extend_from_slice(&[0, 0, 0, 0]);
    m.extend_from_slice(&width.to_be_bytes());
    m.extend_from_slice(&height.to_be_bytes());
    m.extend_from_slice(&0u32.to_be_bytes());
    s.write_all(&m)
        .map_err(|e| format!("VNC SetDesktopSize: {e}"))
}

/// Closes the connection (QEMU ended).
pub fn close() {
    if let Ok(mut held) = CONNECTION.lock() {
        *held = None;
    }
}
