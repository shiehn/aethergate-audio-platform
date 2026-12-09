//! A packet's samples into the callback's interleaved f32. No allocation; unaligned bytes are fine.

use crate::api::Format;

/// Write `out.len()` samples read from `data` (little-endian, `format`) into `out`. `data` holds at least
/// `out.len() × format.bytes()` bytes; any extra is ignored, and any shortfall leaves the rest of `out` silent.
pub(crate) fn to_f32(format: Format, data: &[u8], out: &mut [f32]) {
    let n = format.bytes();
    let have = (data.len() / n).min(out.len());
    let (head, tail) = out.split_at_mut(have);
    tail.fill(0.0);
    let chunks = data.chunks_exact(n);
    match format {
        Format::F32 => {
            for (o, c) in head.iter_mut().zip(chunks) {
                *o = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            }
        }
        Format::I16 => {
            for (o, c) in head.iter_mut().zip(chunks) {
                *o = f32::from(i16::from_le_bytes([c[0], c[1]])) / 32_768.0;
            }
        }
        Format::I24Packed => {
            for (o, c) in head.iter_mut().zip(chunks) {
                // Sign-extend the 3 bytes by placing them in the high bytes of an i32.
                let v = i32::from_le_bytes([0, c[0], c[1], c[2]]) >> 8;
                *o = v as f32 / 8_388_608.0;
            }
        }
        Format::I24In32 | Format::I32 => {
            // The valid bits are the high ones, so both read as a full-scale i32.
            for (o, c) in head.iter_mut().zip(chunks) {
                *o = (f64::from(i32::from_le_bytes([c[0], c[1], c[2], c[3]])) / 2_147_483_648.0)
                    as f32;
            }
        }
    }
}
