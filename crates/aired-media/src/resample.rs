//! Resampling a stereo stream to the program rate, in fixed 1024-frame input chunks.
//!
//! Chunks are counted from the stream's first frame and the last one is zero-padded, so the
//! samples produced depend only on the input stream, never on how it was handed over.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Async, FixedAsync, Resampler, SincInterpolationParameters, WindowFunction};

use crate::decode::PROGRAM_RATE;

/// Source frames per resampler call.
const CHUNK: usize = 1024;
const CHANNELS: usize = 2;

/// Rubato's fixed-input-size sinc resampler (`Async` with `FixedAsync::Input`) at a fixed ratio.
pub(crate) struct ChunkResampler {
    inner: Async<f64>,
    source_rate: u32,
    /// Interleaved stereo source frames not yet resampled (fewer than one chunk between calls).
    pending: Vec<f64>,
    out_buf: Vec<f64>,
    /// Output frames of resampler start-up delay still to drop.
    to_trim: usize,
    in_frames: u64,
    out_frames: u64,
}

impl ChunkResampler {
    pub(crate) fn new(source_rate: u32) -> Result<ChunkResampler, String> {
        let ratio = f64::from(PROGRAM_RATE) / f64::from(source_rate);
        let params = SincInterpolationParameters::new(256, WindowFunction::BlackmanHarris2);
        let inner = Async::<f64>::new_sinc(ratio, 1.0, &params, CHUNK, CHANNELS, FixedAsync::Input)
            .map_err(|e| format!("cannot resample from {source_rate} Hz: {e}"))?;
        Ok(ChunkResampler {
            out_buf: vec![0.0; inner.output_frames_max() * CHANNELS],
            to_trim: inner.output_delay(),
            inner,
            source_rate,
            pending: Vec::with_capacity(2 * CHUNK * CHANNELS),
            in_frames: 0,
            out_frames: 0,
        })
    }

    /// Takes interleaved stereo source frames; appends every program-rate frame now complete.
    pub(crate) fn push(&mut self, frames: &[f32], out: &mut Vec<f32>) -> Result<(), String> {
        self.pending.extend(frames.iter().map(|&x| f64::from(x)));
        self.in_frames += (frames.len() / CHANNELS) as u64;
        let mut used = 0;
        while self.pending.len() - used >= CHUNK * CHANNELS {
            self.process_chunk(used, out)?;
            used += CHUNK * CHANNELS;
        }
        self.pending.drain(..used);
        Ok(())
    }

    /// Ends the stream: resamples the zero-padded last chunk and flushes the resampler, so the
    /// output totals exactly ceil(source frames × 48 000 / source rate) frames.
    pub(crate) fn finish(&mut self, out: &mut Vec<f32>) -> Result<(), String> {
        let rate = u64::from(self.source_rate);
        let expected = (self.in_frames * u64::from(PROGRAM_RATE)).div_ceil(rate);
        let start = out.len();
        // A chunk of all-zero input flushes the resampler's look-ahead; a few always suffice.
        for _ in 0..8 {
            if self.out_frames >= expected {
                break;
            }
            self.pending.resize(CHUNK * CHANNELS, 0.0);
            self.process_chunk(0, out)?;
            self.pending.clear();
        }
        if self.out_frames < expected {
            return Err("resampler did not flush".into());
        }
        let excess = (self.out_frames - expected) as usize;
        let keep = out.len() - (excess * CHANNELS).min(out.len() - start);
        out.truncate(keep);
        self.out_frames = expected;
        Ok(())
    }

    fn process_chunk(&mut self, from: usize, out: &mut Vec<f32>) -> Result<(), String> {
        let input = InterleavedSlice::new(&self.pending[from..from + CHUNK * CHANNELS], CHANNELS, CHUNK)
            .map_err(|e| e.to_string())?;
        let out_cap = self.out_buf.len() / CHANNELS;
        let mut output =
            InterleavedSlice::new_mut(&mut self.out_buf, CHANNELS, out_cap).map_err(|e| e.to_string())?;
        let (_, produced) = self.inner.process_into_buffer(&input, &mut output, None).map_err(|e| e.to_string())?;
        let skip = self.to_trim.min(produced);
        self.to_trim -= skip;
        out.extend(self.out_buf[skip * CHANNELS..produced * CHANNELS].iter().map(|&x| x as f32));
        self.out_frames += (produced - skip) as u64;
        Ok(())
    }
}
