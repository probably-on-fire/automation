//! Minimal 16-bit PCM WAV writer, with an optional Broadcast Wave `cart` chunk (AES46-2002).

use std::io::{self, Write};
use std::path::Path;

/// Size of the fixed part of the AES46 cart chunk (through the URL field); no tag text follows.
const CART_SIZE: usize = 2048;
/// Offset of the eight post-timer entries inside the cart chunk.
const POST_TIMER_OFFSET: usize = 684;
const MAX_TIMERS: usize = 8;

/// Writes interleaved `samples` (f32, -1.0..=1.0) as a 16-bit PCM WAV file.
pub fn write_wav_i16(path: &Path, rate: u32, channels: u16, samples: &[f32]) -> io::Result<()> {
    write(path, rate, channels, samples, None)
}

/// Like [`write_wav_i16`], with an AES46 `cart` chunk (before `data`) carrying `timers`: each is
/// a four-byte ASCII usage id and a value in samples-or-milliseconds as the caller defines.
/// At most eight timers fit; unused slots are zero.
pub fn write_wav_with_cart(
    path: &Path,
    rate: u32,
    channels: u16,
    samples: &[f32],
    timers: &[([u8; 4], u32)],
) -> io::Result<()> {
    if timers.len() > MAX_TIMERS {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a cart chunk holds at most 8 post timers"));
    }
    write(path, rate, channels, samples, Some(timers))
}

fn to_i16(x: f32) -> i16 {
    (x.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

fn cart_chunk(timers: &[([u8; 4], u32)]) -> Vec<u8> {
    let mut c = vec![0u8; CART_SIZE];
    c[..4].copy_from_slice(b"0101");
    for (i, (id, value)) in timers.iter().enumerate() {
        let at = POST_TIMER_OFFSET + i * 8;
        c[at..at + 4].copy_from_slice(id);
        c[at + 4..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    c
}

fn write(path: &Path, rate: u32, channels: u16, samples: &[f32], timers: Option<&[([u8; 4], u32)]>) -> io::Result<()> {
    let too_big = || io::Error::new(io::ErrorKind::InvalidInput, "audio too large for a WAV file");
    let data_len = u32::try_from(samples.len() * 2).map_err(|_| too_big())?;
    let block_align = channels.checked_mul(2).ok_or_else(too_big)?;
    let byte_rate = rate.checked_mul(u32::from(block_align)).ok_or_else(too_big)?;
    let cart = timers.map(cart_chunk);
    let pad = data_len & 1;
    let cart_total = cart.as_ref().map_or(0, |c| 8 + c.len() as u32 + (c.len() as u32 & 1));
    let riff_len = (4u32 + 24 + 8)
        .checked_add(cart_total)
        .and_then(|n| n.checked_add(data_len + pad))
        .ok_or_else(too_big)?;

    let mut out = Vec::with_capacity(riff_len as usize + 8);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    if let Some(c) = &cart {
        out.extend_from_slice(b"cart");
        out.extend_from_slice(&(c.len() as u32).to_le_bytes());
        out.extend_from_slice(c);
        if c.len() & 1 == 1 {
            out.push(0);
        }
    }
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for &s in samples {
        out.extend_from_slice(&to_i16(s).to_le_bytes());
    }
    // Samples are 16-bit so data_len is always even; the pad is kept for RIFF correctness.
    if pad == 1 {
        out.push(0);
    }
    std::fs::File::create(path)?.write_all(&out)
}
