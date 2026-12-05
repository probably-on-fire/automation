//! Opus packets decoded with libopus (through the `opus` crate, which builds the libopus source
//! that `audiopus_sys` vendors). Symphonia's Ogg reader finds the packets and trims the end of
//! the stream at the last page's granule position; this module reads the identification header
//! (`OpusHead`, RFC 7845 §5.1) and decodes each packet to interleaved `f32` at 48 kHz.
//!
//! Only channel mapping family 0 (mono or stereo, one Opus stream) is played; other families
//! (surround, ambisonics, several streams) are [`MediaError::Unsupported`]. The header's output
//! gain is applied by libopus itself (`OPUS_SET_GAIN`).
//!
//! libopus's float decoder gives the same samples for the same packets every time in one build
//! (it keeps no state but the stream's own); a packet it rejects is dropped, never concealed.

use crate::decode::MediaError;

/// The most samples one Opus packet holds per channel: 120 ms at 48 kHz.
const MAX_PACKET_FRAMES: usize = 5_760;

/// What the `OpusHead` packet says that decoding needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OpusHead {
    pub channels: u16,
    /// Samples (at 48 kHz) to drop from the start of the decoded stream.
    pub pre_skip: u16,
    /// Q7.8 dB, applied by the decoder.
    pub output_gain: i16,
}

/// Reads the identification header Symphonia hands over as the track's extra data.
pub(crate) fn parse_head(head: &[u8]) -> Result<OpusHead, MediaError> {
    let bad = |why: &str| MediaError::Decode(format!("Opus header: {why}"));
    if head.len() < 19 || &head[..8] != b"OpusHead" {
        return Err(bad("too short or not an OpusHead packet"));
    }
    // Version: the major part (upper nibble) must be 0.
    if head[8] >> 4 != 0 {
        return Err(MediaError::Unsupported(format!("Opus header version {}", head[8])));
    }
    let channels = u16::from(head[9]);
    let pre_skip = u16::from_le_bytes([head[10], head[11]]);
    let output_gain = i16::from_le_bytes([head[16], head[17]]);
    let mapping_family = head[18];
    if mapping_family != 0 {
        return Err(MediaError::Unsupported(format!(
            "Opus channel mapping family {mapping_family} ({channels} channels): only mono and stereo are played"
        )));
    }
    if !(1..=2).contains(&channels) {
        return Err(bad(&format!("{channels} channels with mapping family 0")));
    }
    Ok(OpusHead { channels, pre_skip, output_gain })
}

/// One Opus stream's decoder.
pub(crate) struct OpusCodec {
    decoder: opus::Decoder,
    channels: usize,
    /// The last packet's samples, interleaved.
    pcm: Vec<f32>,
}

impl OpusCodec {
    pub(crate) fn new(head: &OpusHead) -> Result<OpusCodec, MediaError> {
        let layout = if head.channels == 1 { opus::Channels::Mono } else { opus::Channels::Stereo };
        let mut decoder = opus::Decoder::new(48_000, layout)
            .map_err(|e| MediaError::Decode(format!("Opus decoder: {e}")))?;
        if head.output_gain != 0 {
            decoder
                .set_gain(i32::from(head.output_gain))
                .map_err(|e| MediaError::Decode(format!("Opus output gain: {e}")))?;
        }
        let channels = usize::from(head.channels);
        Ok(OpusCodec { decoder, channels, pcm: vec![0.0; MAX_PACKET_FRAMES * channels] })
    }

    pub(crate) fn channels(&self) -> usize {
        self.channels
    }

    /// Decodes one packet; its samples, interleaved. Err for a packet libopus rejects (or an
    /// empty one, which libopus would conceal as lost): the caller drops it as damaged.
    pub(crate) fn decode(&mut self, packet: &[u8]) -> Result<&[f32], String> {
        if packet.is_empty() {
            return Err("an empty Opus packet".into());
        }
        let frames = self.decoder.decode_float(packet, &mut self.pcm, false).map_err(|e| e.to_string())?;
        Ok(&self.pcm[..frames * self.channels])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(channels: u8, pre_skip: u16, gain: i16, family: u8) -> Vec<u8> {
        let mut h = b"OpusHead".to_vec();
        h.extend_from_slice(&[1, channels]);
        h.extend_from_slice(&pre_skip.to_le_bytes());
        h.extend_from_slice(&48_000u32.to_le_bytes());
        h.extend_from_slice(&gain.to_le_bytes());
        h.push(family);
        h
    }

    #[test]
    fn reads_the_identification_header() {
        let h = parse_head(&head(2, 312, -256, 0)).unwrap();
        assert_eq!(h, OpusHead { channels: 2, pre_skip: 312, output_gain: -256 });
        assert_eq!(parse_head(&head(1, 0, 0, 0)).unwrap().channels, 1);
    }

    #[test]
    fn surround_and_odd_headers_are_refused() {
        assert!(matches!(parse_head(&head(6, 312, 0, 1)), Err(MediaError::Unsupported(_))));
        assert!(matches!(parse_head(&head(2, 312, 0, 255)), Err(MediaError::Unsupported(_))));
        assert!(matches!(parse_head(&head(3, 312, 0, 0)), Err(MediaError::Decode(_))));
        assert!(matches!(parse_head(&head(0, 312, 0, 0)), Err(MediaError::Decode(_))));
        assert!(parse_head(&head(2, 312, 0, 0)[..18]).is_err());
        let mut v2 = head(2, 312, 0, 0);
        v2[8] = 0x10;
        assert!(matches!(parse_head(&v2), Err(MediaError::Unsupported(_))));
    }

    #[test]
    fn rejected_and_empty_packets_are_errors_not_panics() {
        let mut c = OpusCodec::new(&OpusHead { channels: 2, pre_skip: 0, output_gain: 0 }).unwrap();
        assert!(c.decode(&[]).is_err());
        // Code 3 (a frame count follows) with no count byte: malformed.
        assert!(c.decode(&[0x03]).is_err());
        // A CELT frame of garbage decodes to 20 ms of something, without panicking.
        let n = c.decode(&[0xFC, 0xFF, 0xFE, 0x00, 0x12]).map(<[f32]>::len);
        assert!(matches!(n, Ok(1_920) | Err(_)), "{n:?}");
    }
}
