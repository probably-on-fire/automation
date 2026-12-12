//! The Noise IK handshake and the transport cipher, through `snow`'s public interface only
//! (`remote-link.md` sections 2, 3 and 5).
//!
//! Nothing here reads a clock or a random source. The one random value a handshake needs (the
//! ephemeral private key) is handed in by the caller as 32 bytes, so a handshake can be built
//! again from the same bytes: that is how a failed read leaves no trace (section 13), and how
//! the contract's test vectors are reproduced.

use snow::params::{CipherChoice, DHChoice, HashChoice, NoiseParams};
use snow::resolvers::{CryptoResolver, DefaultResolver};
use snow::types::{Cipher, Dh, Hash, Random};
use snow::{Builder, HandshakeState, StatelessTransportState};

use crate::keys::wipe;

/// The Noise protocol name fixed by `remote-link.md` section 2.
pub const PROTOCOL_NAME: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
/// The prologue: the 15 ASCII bytes `AiredRemoteLink` and the version byte.
pub const PROLOGUE: [u8; 16] = *b"AiredRemoteLink\x01";

/// The authentication tag ChaCha20-Poly1305 adds to every encrypted part.
pub const TAG_LEN: usize = 16;
/// Noise message 1 without its payload: `e` (32) and the encrypted `s` (32 + 16).
pub(crate) const MSG1_OVERHEAD: usize = 32 + 32 + TAG_LEN + TAG_LEN;
/// Noise message 2 without its payload: `e` (32) and the payload's tag.
pub(crate) const MSG2_OVERHEAD: usize = 32 + TAG_LEN;

/// Why a handshake step failed. Deliberately says nothing more: the caller's answer to every
/// failure is silence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NoiseFailed;

/// A random source that gives out one ephemeral private key and then refuses.
struct OneKey {
    key: [u8; 32],
    used: bool,
}

impl Random for OneKey {
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), snow::Error> {
        if self.used || dest.len() != self.key.len() {
            return Err(snow::Error::Rng);
        }
        dest.copy_from_slice(&self.key);
        self.used = true;
        wipe(&mut self.key);
        Ok(())
    }
}

impl Drop for OneKey {
    fn drop(&mut self) {
        wipe(&mut self.key);
    }
}

/// `snow`'s X25519 with one addition: when it is dropped, the private key it holds is
/// overwritten. `snow` keeps one of these for the long-term key and one for the one-time key
/// of every handshake, and never clears them itself.
struct WipingDh(Box<dyn Dh>);

impl Dh for WipingDh {
    fn name(&self) -> &'static str {
        self.0.name()
    }
    fn pub_len(&self) -> usize {
        self.0.pub_len()
    }
    fn priv_len(&self) -> usize {
        self.0.priv_len()
    }
    fn set(&mut self, privkey: &[u8]) {
        self.0.set(privkey);
    }
    fn generate(&mut self, rng: &mut dyn Random) -> Result<(), snow::Error> {
        self.0.generate(rng)
    }
    fn pubkey(&self) -> &[u8] {
        self.0.pubkey()
    }
    fn privkey(&self) -> &[u8] {
        self.0.privkey()
    }
    fn dh(&self, pubkey: &[u8], out: &mut [u8]) -> Result<(), snow::Error> {
        self.0.dh(pubkey, out)
    }
    fn dh_len(&self) -> usize {
        self.0.dh_len()
    }
}

impl WipingDh {
    /// Overwrites the private key where it lies. The only way in is to set another key.
    fn scrub(&mut self) {
        self.0.set(&[0u8; 32]);
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for WipingDh {
    fn drop(&mut self) {
        self.scrub();
    }
}

/// `snow`'s ChaCha20-Poly1305 with the same addition: the key is overwritten on drop. The
/// handshake's cipher and both transport ciphers of every session are these.
struct WipingCipher(Box<dyn Cipher>);

impl Cipher for WipingCipher {
    fn name(&self) -> &'static str {
        self.0.name()
    }
    fn set(&mut self, key: &[u8; 32]) {
        self.0.set(key);
    }
    fn encrypt(&self, nonce: u64, authtext: &[u8], plaintext: &[u8], out: &mut [u8]) -> usize {
        self.0.encrypt(nonce, authtext, plaintext, out)
    }
    fn decrypt(&self, nonce: u64, authtext: &[u8], ciphertext: &[u8], out: &mut [u8]) -> Result<usize, snow::Error> {
        self.0.decrypt(nonce, authtext, ciphertext, out)
    }
}

impl WipingCipher {
    fn scrub(&mut self) {
        self.0.set(&[0u8; 32]);
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for WipingCipher {
    fn drop(&mut self) {
        self.scrub();
    }
}

/// `snow`'s own pure-Rust primitives, with the random source replaced by [`OneKey`] and the
/// key-holding ones wrapped so they clear themselves.
struct Resolver {
    ephemeral: [u8; 32],
}

impl CryptoResolver for Resolver {
    fn resolve_rng(&self) -> Option<Box<dyn Random>> {
        Some(Box::new(OneKey { key: self.ephemeral, used: false }))
    }
    fn resolve_dh(&self, choice: &DHChoice) -> Option<Box<dyn Dh>> {
        Some(Box::new(WipingDh(DefaultResolver.resolve_dh(choice)?)))
    }
    fn resolve_hash(&self, choice: &HashChoice) -> Option<Box<dyn Hash>> {
        DefaultResolver.resolve_hash(choice)
    }
    fn resolve_cipher(&self, choice: &CipherChoice) -> Option<Box<dyn Cipher>> {
        Some(Box::new(WipingCipher(DefaultResolver.resolve_cipher(choice)?)))
    }
}

impl Drop for Resolver {
    fn drop(&mut self) {
        wipe(&mut self.ephemeral);
    }
}

fn builder<'a>(ephemeral: &[u8; 32]) -> Result<Builder<'a>, NoiseFailed> {
    let params: NoiseParams = PROTOCOL_NAME.parse().map_err(|_| NoiseFailed)?;
    Ok(Builder::with_resolver(params, Box::new(Resolver { ephemeral: *ephemeral })))
}

fn wiping_dh() -> Option<WipingDh> {
    Some(WipingDh(DefaultResolver.resolve_dh(&DHChoice::Curve25519)?))
}

/// The X25519 public key of a private key.
pub(crate) fn public_key(private: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    if let Some(mut dh) = wiping_dh() {
        dh.set(private);
        out.copy_from_slice(&dh.pubkey()[..32]);
    }
    out
}

/// Whether a public key is one of the few "low-order" values with which every key agreement
/// gives the same all-zero secret. Such a key is nobody's identity: a handshake that names it
/// is refused. (X25519 clears the cofactor, so one agreement with any private key shows it.)
pub(crate) fn is_low_order(public: &[u8; 32]) -> bool {
    let Some(mut dh) = wiping_dh() else { return true };
    let mut probe = [0x55u8; 32];
    dh.set(&probe);
    wipe(&mut probe);
    let mut shared = [0xffu8; 32];
    let failed = dh.dh(public, &mut shared).is_err();
    let zero = crate::keys::constant_time_eq(&shared, &[0u8; 32]);
    wipe(&mut shared);
    failed || zero
}

/// BLAKE2s-256 of `data`.
pub(crate) fn blake2s(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    if let Some(mut hash) = DefaultResolver.resolve_hash(&HashChoice::Blake2s) {
        hash.reset();
        hash.input(data);
        hash.result(&mut out);
    }
    out
}

/// One direction pair of transport keys: seals what this end sends, opens what it receives.
/// The nonce is always the datagram's counter (`remote-link.md` section 3).
pub(crate) struct Transport {
    state: StatelessTransportState,
}

impl Transport {
    /// Encrypts `plain` into `out` (which must hold `plain.len() + TAG_LEN`). `None` if it
    /// does not fit or the counter is the one value Noise forbids.
    pub(crate) fn seal(&self, counter: u64, plain: &[u8], out: &mut [u8]) -> Option<usize> {
        if out.len() < plain.len() + TAG_LEN || counter == u64::MAX {
            return None;
        }
        self.state.write_message(counter, plain, out).ok()
    }

    /// Checks the tag and decrypts `sealed` into `out` (which must hold
    /// `sealed.len() - TAG_LEN`). `None` if the tag is wrong.
    pub(crate) fn open(&self, counter: u64, sealed: &[u8], out: &mut [u8]) -> Option<usize> {
        if sealed.len() < TAG_LEN || out.len() < sealed.len() - TAG_LEN || counter == u64::MAX {
            return None;
        }
        self.state.read_message(counter, sealed, out).ok()
    }
}

/// The phone's half of a handshake, after message 1 was written.
pub(crate) struct Initiator {
    state: HandshakeState,
}

/// Builds Noise message 1 (with `payload` inside) into `out`. The same arguments always give
/// the same bytes.
pub(crate) fn initiate(
    local_private: &[u8; 32],
    station_public: &[u8; 32],
    ephemeral: &[u8; 32],
    payload: &[u8],
    out: &mut [u8],
) -> Result<(Initiator, usize), NoiseFailed> {
    if out.len() < payload.len() + MSG1_OVERHEAD {
        return Err(NoiseFailed);
    }
    let mut state = builder(ephemeral)?
        .local_private_key(local_private)
        .and_then(|b| b.remote_public_key(station_public))
        .and_then(|b| b.prologue(&PROLOGUE))
        .and_then(Builder::build_initiator)
        .map_err(|_| NoiseFailed)?;
    let n = state.write_message(payload, out).map_err(|_| NoiseFailed)?;
    Ok((Initiator { state }, n))
}

impl Initiator {
    /// Reads Noise message 2. On success: the session's transport keys, the payload's length,
    /// and the handshake hash.
    pub(crate) fn finish(
        mut self,
        message2: &[u8],
        payload_out: &mut [u8],
    ) -> Result<(Transport, usize, [u8; 32]), NoiseFailed> {
        if message2.len() < MSG2_OVERHEAD || payload_out.len() < message2.len() - MSG2_OVERHEAD {
            return Err(NoiseFailed);
        }
        let n = self.state.read_message(message2, payload_out).map_err(|_| NoiseFailed)?;
        let hash = handshake_hash(&self.state);
        let state = self.state.into_stateless_transport_mode().map_err(|_| NoiseFailed)?;
        Ok((Transport { state }, n, hash))
    }
}

/// The station's half of a handshake, after message 1 was read.
pub(crate) struct Responder {
    state: HandshakeState,
    /// The phone's static public key, learnt from message 1.
    pub(crate) phone_key: [u8; 32],
}

/// Reads Noise message 1. An error means "not for this station, or damaged": no answer.
pub(crate) fn respond(
    local_private: &[u8; 32],
    ephemeral: &[u8; 32],
    message1: &[u8],
    payload_out: &mut [u8],
) -> Result<(Responder, usize), NoiseFailed> {
    if message1.len() < MSG1_OVERHEAD || payload_out.len() < message1.len() - MSG1_OVERHEAD {
        return Err(NoiseFailed);
    }
    let mut state = builder(ephemeral)?
        .local_private_key(local_private)
        .and_then(|b| b.prologue(&PROLOGUE))
        .and_then(Builder::build_responder)
        .map_err(|_| NoiseFailed)?;
    let n = state.read_message(message1, payload_out).map_err(|_| NoiseFailed)?;
    let mut phone_key = [0u8; 32];
    match state.get_remote_static() {
        Some(key) if key.len() == 32 => phone_key.copy_from_slice(key),
        _ => return Err(NoiseFailed),
    }
    if is_low_order(&phone_key) {
        return Err(NoiseFailed);
    }
    Ok((Responder { state, phone_key }, n))
}

impl Responder {
    /// Writes Noise message 2 (with `payload` inside) into `out`. On success: the session's
    /// transport keys, the message's length, and the handshake hash.
    pub(crate) fn finish(
        mut self,
        payload: &[u8],
        out: &mut [u8],
    ) -> Result<(Transport, usize, [u8; 32]), NoiseFailed> {
        if out.len() < payload.len() + MSG2_OVERHEAD {
            return Err(NoiseFailed);
        }
        let n = self.state.write_message(payload, out).map_err(|_| NoiseFailed)?;
        let hash = handshake_hash(&self.state);
        let state = self.state.into_stateless_transport_mode().map_err(|_| NoiseFailed)?;
        Ok((Transport { state }, n, hash))
    }
}

fn handshake_hash(state: &HandshakeState) -> [u8; 32] {
    let mut out = [0u8; 32];
    let hash = state.get_handshake_hash();
    if hash.len() == 32 {
        out.copy_from_slice(hash);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The well-known low-order points of Curve25519 (and two ordinary keys that are not).
    #[test]
    fn low_order_keys_are_told_apart() {
        let mut one = [0u8; 32];
        one[0] = 1;
        let mut p_minus_1 = [0xffu8; 32];
        p_minus_1[0] = 0xec;
        p_minus_1[31] = 0x7f;
        let mut p = p_minus_1;
        p[0] = 0xed;
        let mut p_plus_1 = p_minus_1;
        p_plus_1[0] = 0xee;
        for (name, key) in [("zero", [0u8; 32]), ("one", one), ("p-1", p_minus_1), ("p", p), ("p+1", p_plus_1)] {
            assert!(is_low_order(&key), "{name}");
        }
        assert!(!is_low_order(&public_key(&[7u8; 32])));
        assert!(!is_low_order(&public_key(&[0x20u8; 32])));
    }

    /// A handshake that names a low-order key as the phone's identity is not readable.
    #[test]
    fn a_handshake_from_a_low_order_identity_is_refused() {
        // A phone whose private key is such that... there is none: so the check is shown on
        // the function `respond` relies on, and on an ordinary handshake still passing.
        let station = [3u8; 32];
        let station_public = public_key(&station);
        let mut message = [0u8; 200];
        let (_, n) = initiate(&[9u8; 32], &station_public, &[4u8; 32], b"hello", &mut message).unwrap();
        let mut payload = [0u8; 200];
        let (responder, len) = respond(&station, &[5u8; 32], &message[..n], &mut payload).unwrap();
        assert_eq!(&payload[..len], b"hello");
        assert_eq!(responder.phone_key, public_key(&[9u8; 32]));
    }

    /// What `Drop` does to the key holders inside `snow`: afterwards the key is gone from
    /// where it lay.
    #[test]
    fn the_key_holders_inside_snow_are_scrubbed() {
        let mut dh = wiping_dh().unwrap();
        dh.set(&[0x42; 32]);
        assert_eq!(dh.privkey(), &[0x42; 32]);
        dh.scrub();
        assert_eq!(dh.privkey(), &[0u8; 32]);

        let resolver = Resolver { ephemeral: [1; 32] };
        let mut cipher = resolver.resolve_cipher(&CipherChoice::ChaChaPoly).unwrap();
        let mut zero = resolver.resolve_cipher(&CipherChoice::ChaChaPoly).unwrap();
        cipher.set(&[0x42; 32]);
        zero.set(&[0u8; 32]);
        let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
        cipher.encrypt(1, &[], b"sixteen byte msg", &mut a);
        zero.encrypt(1, &[], b"sixteen byte msg", &mut b);
        assert_ne!(a, b);
        // The resolver hands out the wiping kind: its `Drop` runs `scrub`. Shown on one made
        // by hand, since a dropped box cannot be looked into.
        let mut wiping = WipingCipher(DefaultResolver.resolve_cipher(&CipherChoice::ChaChaPoly).unwrap());
        wiping.set(&[0x42; 32]);
        wiping.scrub();
        wiping.encrypt(1, &[], b"sixteen byte msg", &mut a);
        assert_eq!(a, b, "after the scrub it encrypts as the all-zero key does");
    }
}
