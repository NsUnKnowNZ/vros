//! Screenshots (QMP `screendump`, PPM) and golden-image comparison (PNG).

use crate::Result;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// An RGB image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgb {
    /// Width in pixels.
    pub width: usize,
    /// Height in pixels.
    pub height: usize,
    /// `width * height * 3` bytes.
    pub data: Vec<u8>,
}

impl Rgb {
    /// Copies out a rectangle.
    pub fn crop(&self, x: usize, y: usize, w: usize, h: usize) -> Option<Rgb> {
        if x + w > self.width || y + h > self.height {
            return None;
        }
        let mut data = Vec::with_capacity(w * h * 3);
        for row in y..y + h {
            let start = (row * self.width + x) * 3;
            data.extend_from_slice(&self.data[start..start + w * 3]);
        }
        Some(Rgb {
            width: w,
            height: h,
            data,
        })
    }

    /// Writes a PNG.
    pub fn save_png(&self, path: &Path) -> Result<()> {
        let file = std::fs::File::create(path)
            .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        let mut enc = png::Encoder::new(
            std::io::BufWriter::new(file),
            self.width as u32,
            self.height as u32,
        );
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| e.to_string())?;
        writer
            .write_image_data(&self.data)
            .map_err(|e| e.to_string())
    }

    /// Reads an 8-bit RGB PNG.
    pub fn load_png(path: &Path) -> Result<Rgb> {
        let file = std::fs::File::open(path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        let mut reader = png::Decoder::new(std::io::BufReader::new(file))
            .read_info()
            .map_err(|e| e.to_string())?;
        let mut data = vec![0; reader.output_buffer_size().unwrap_or(0)];
        let info = reader.next_frame(&mut data).map_err(|e| e.to_string())?;
        if info.color_type != png::ColorType::Rgb || info.bit_depth != png::BitDepth::Eight {
            return Err(format!("{} is not an 8-bit RGB PNG", path.display()));
        }
        data.truncate(info.buffer_size());
        Ok(Rgb {
            width: info.width as usize,
            height: info.height as usize,
            data,
        })
    }

    pub fn parse_ppm(bytes: &[u8]) -> Result<Rgb> {
        // "P6\n<w> <h>\n255\n" then binary RGB.
        let mut fields = Vec::new();
        let mut pos = 0;
        while fields.len() < 4 {
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            let start = pos;
            while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            fields.push(String::from_utf8_lossy(&bytes[start..pos]).into_owned());
        }
        pos += 1;
        let (w, h): (usize, usize) = (
            fields[1].parse().map_err(|_| "bad PPM")?,
            fields[2].parse().map_err(|_| "bad PPM")?,
        );
        if fields[0] != "P6" || fields[3] != "255" || bytes.len() < pos + w * h * 3 {
            return Err("unexpected screendump format".into());
        }
        Ok(Rgb {
            width: w,
            height: h,
            data: bytes[pos..pos + w * h * 3].to_vec(),
        })
    }
}

/// Takes a screenshot through QMP on `port`, saving the PPM to `path`.
pub fn screendump(port: u16, path: &Path) -> Result<Rgb> {
    let _ = std::fs::remove_file(path);
    let file = path.to_string_lossy().replace('\\', "\\\\");
    qmp(
        port,
        &[format!(
            "{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{file}\"}}}}"
        )],
    )?;
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read screendump: {e}"))?;
    Rgb::parse_ppm(&bytes)
}

/// Runs QMP commands (JSON objects, one per entry) on `port`, in order,
/// each after the previous one returned.
pub fn qmp(port: u16, commands: &[String]) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let stream = loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("cannot connect to QMP: {e}")),
        }
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| e.to_string())?;
    let mut writer = stream.try_clone().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let mut expect_return = || -> Result<()> {
        loop {
            line.clear();
            reader
                .read_line(&mut line)
                .map_err(|e| format!("QMP: {e}"))?;
            if line.contains("\"return\"") {
                return Ok(());
            }
            if line.contains("\"error\"") || line.is_empty() {
                return Err(format!("QMP error: {}", line.trim()));
            }
        }
    };
    // Capabilities negotiation first; the greeting line is skipped while
    // waiting for its return.
    for command in std::iter::once("{\"execute\":\"qmp_capabilities\"}")
        .chain(commands.iter().map(String::as_str))
    {
        writer
            .write_all(format!("{command}\n").as_bytes())
            .map_err(|e| e.to_string())?;
        expect_return()?;
    }
    Ok(())
}

/// QMP `screendump` of one head of the two-output display (`video0`).
pub fn screendump_head_command(path: &Path, head: u32) -> String {
    let file = path.to_string_lossy().replace('\\', "\\\\");
    format!(
        "{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{file}\",\"device\":\"video0\",\"head\":{head}}}}}"
    )
}
