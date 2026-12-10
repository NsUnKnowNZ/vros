//! EBML, the element layer under WebM (RFC 8794): every element is an
//! id, a size and that many bytes, and the bytes of a "master" element
//! are elements again.

use alloc::string::String;

use crate::Error;

/// An element id at the front of `data`, with its length marker as part
/// of the number (the way ids are written down), and its length in bytes.
/// `None` when `data` ends before the id does.
pub(crate) fn id(data: &[u8]) -> Result<Option<(u32, usize)>, Error> {
    let Some(first) = data.first() else {
        return Ok(None);
    };
    let len = first.leading_zeros() as usize + 1;
    if len > 4 {
        return Err(Error::Invalid("an element id longer than four bytes"));
    }
    let Some(bytes) = data.get(..len) else {
        return Ok(None);
    };
    let value = bytes.iter().fold(0u32, |v, b| (v << 8) | u32::from(*b));
    Ok(Some((value, len)))
}

/// A variable-length number at the front of `data` (an element's size, a
/// block's track number, a lace size) and its length in bytes. The number
/// is `None` when all its bits are ones, which as a size means "not
/// known". The outer `None`: `data` ends before the number does.
pub(crate) fn vint(data: &[u8]) -> Result<Option<(Option<u64>, usize)>, Error> {
    let Some(first) = data.first() else {
        return Ok(None);
    };
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(Error::Invalid("a number longer than eight bytes"));
    }
    let Some(bytes) = data.get(..len) else {
        return Ok(None);
    };
    let all = bytes.iter().fold(0u64, |v, b| (v << 8) | u64::from(*b));
    let ones = (1u64 << (7 * len)) - 1;
    let value = all & ones;
    Ok(Some(((value != ones).then_some(value), len)))
}

/// The number in an unsigned-integer element.
pub(crate) fn uint(data: &[u8]) -> Result<u64, Error> {
    if data.len() > 8 {
        return Err(Error::Invalid("an integer longer than eight bytes"));
    }
    Ok(data.iter().fold(0u64, |v, b| (v << 8) | u64::from(*b)))
}

/// The number in a signed-integer element.
pub(crate) fn sint(data: &[u8]) -> Result<i64, Error> {
    let value = uint(data)?;
    let bits = 8 * data.len() as u32;
    if bits == 0 || bits == 64 {
        return Ok(value as i64);
    }
    // Sign-extend from the element's own width.
    let shift = 64 - bits;
    Ok(((value << shift) as i64) >> shift)
}

/// The number in a float element (four or eight bytes, or none for 0).
pub(crate) fn float(data: &[u8]) -> Result<f64, Error> {
    match *data {
        [] => Ok(0.0),
        [a, b, c, d] => Ok(f64::from(f32::from_be_bytes([a, b, c, d]))),
        [a, b, c, d, e, f, g, h] => Ok(f64::from_be_bytes([a, b, c, d, e, f, g, h])),
        _ => Err(Error::Invalid("a float that is not four or eight bytes")),
    }
}

/// The text in a string element: up to its first zero byte.
pub(crate) fn string(data: &[u8]) -> String {
    let end = data.iter().position(|b| *b == 0).unwrap_or(data.len());
    String::from_utf8_lossy(&data[..end]).into_owned()
}

/// The elements inside a master element whose bytes are all here.
pub(crate) struct Children<'a> {
    data: &'a [u8],
}

pub(crate) fn children(data: &[u8]) -> Children<'_> {
    Children { data }
}

impl<'a> Iterator for Children<'a> {
    type Item = Result<(u32, &'a [u8]), Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.data.is_empty() {
            return None;
        }
        let cut = Error::Invalid("an element runs past the end of the one it is in");
        let step = || -> Result<(u32, &'a [u8], usize), Error> {
            let (id, id_len) = id(self.data)?.ok_or(cut)?;
            let (size, size_len) = vint(&self.data[id_len..])?.ok_or(cut)?;
            let size = size.ok_or(Error::Invalid("an element inside a small one has no size"))?;
            let start = id_len + size_len;
            let end = usize::try_from(size)
                .ok()
                .and_then(|s| start.checked_add(s))
                .filter(|end| *end <= self.data.len())
                .ok_or(cut)?;
            Ok((id, &self.data[start..end], end))
        };
        match step() {
            Ok((id, body, end)) => {
                self.data = &self.data[end..];
                Some(Ok((id, body)))
            }
            Err(e) => {
                self.data = &[];
                Some(Err(e))
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod write {
    //! The writing side, for tests that build files element by element.

    use alloc::vec::Vec;

    /// The bytes of an id as written.
    pub(crate) fn id(id: u32) -> Vec<u8> {
        let bytes = id.to_be_bytes();
        let skip = bytes.iter().position(|b| *b != 0).unwrap_or(3);
        bytes[skip..].to_vec()
    }

    /// A size (or any variable-length number) in `len` bytes.
    pub(crate) fn vint(value: u64, len: usize) -> Vec<u8> {
        let all = value | (1u64 << (7 * len));
        all.to_be_bytes()[8 - len..].to_vec()
    }

    /// The "not known" size in `len` bytes.
    pub(crate) fn unknown(len: usize) -> Vec<u8> {
        vint((1u64 << (7 * len)) - 1, len)
    }

    /// The shortest length a size fits in.
    fn fit(value: u64) -> usize {
        (1..8)
            .find(|len| value < (1u64 << (7 * len)) - 1)
            .unwrap_or(8)
    }

    /// An element: id, size, body.
    pub(crate) fn el(id_: u32, body: &[u8]) -> Vec<u8> {
        let mut out = id(id_);
        out.extend(vint(body.len() as u64, fit(body.len() as u64)));
        out.extend_from_slice(body);
        out
    }

    /// An element whose size is written as "not known".
    pub(crate) fn open(id_: u32, body: &[u8]) -> Vec<u8> {
        let mut out = id(id_);
        out.extend(unknown(8));
        out.extend_from_slice(body);
        out
    }

    /// An unsigned-integer element in as few bytes as hold it.
    pub(crate) fn uint(id_: u32, value: u64) -> Vec<u8> {
        let bytes = value.to_be_bytes();
        let skip = bytes.iter().position(|b| *b != 0).unwrap_or(7);
        el(id_, &bytes[skip..])
    }
}
