//! Identity keys and the names made from them (`remote-link.md` section 2).

use std::fmt;

use crate::noise;

/// Overwrites secret bytes with zeros in a way the compiler may not skip.
pub(crate) fn wipe(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference to one byte.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Compares two byte strings in time that depends only on their lengths.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
        // SAFETY: `diff` is a live local; reading it through a volatile read only stops the
        // compiler from proving the loop can end early.
        diff = unsafe { std::ptr::read_volatile(&diff) };
    }
    diff == 0
}

/// Secret bytes this crate holds: overwritten with zeros when dropped, never printed.
///
/// Every copy of key material that this crate controls lives in one of these (or in a local
/// that is wiped by hand before it goes out of scope).
pub(crate) struct Secret<const N: usize>(pub(crate) [u8; N]);

impl<const N: usize> Drop for Secret<N> {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

impl<const N: usize> fmt::Debug for Secret<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(secret)")
    }
}

/// An X25519 key pair: a station's identity or a phone's.
///
/// The private half never appears in `Debug` output, events or errors. It leaves this type
/// only through [`Identity::private_bytes`], for the one file that stores it.
pub struct Identity {
    private: Secret<32>,
    public: [u8; 32],
}

impl Identity {
    /// Makes a new key pair from 32 bytes of the caller's random source.
    pub fn generate(random: &mut dyn FnMut(&mut [u8])) -> Identity {
        let mut private = [0u8; 32];
        random(&mut private);
        let identity = Identity::from_private(private);
        wipe(&mut private);
        identity
    }

    /// The key pair of a stored private key.
    #[must_use]
    pub fn from_private(mut bytes: [u8; 32]) -> Identity {
        let identity = Identity { public: noise::public_key(&bytes), private: Secret(bytes) };
        wipe(&mut bytes);
        identity
    }

    /// The 32 private bytes, for storing in a file only the owner can read. Never log them.
    /// The copy this gives out is the caller's to overwrite when it has been written.
    #[must_use]
    pub fn private_bytes(&self) -> [u8; 32] {
        self.private.0
    }

    /// The public key.
    #[must_use]
    pub fn public(&self) -> [u8; 32] {
        self.public
    }

    /// The key id: the first 16 bytes of BLAKE2s-256 of the public key.
    #[must_use]
    pub fn key_id(&self) -> [u8; 16] {
        key_id(&self.public)
    }

    pub(crate) fn private(&self) -> &[u8; 32] {
        &self.private.0
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity(key id {})", hex(&self.key_id()))
    }
}

/// The key id of a public key: the first 16 bytes of its BLAKE2s-256.
#[must_use]
pub fn key_id(public: &[u8; 32]) -> [u8; 16] {
    let mut out = [0u8; 16];
    out.copy_from_slice(&noise::blake2s(public)[..16]);
    out
}

/// A phone's device id: the first 8 bytes of BLAKE2s-256 of its public key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PhoneId(pub [u8; 8]);

impl PhoneId {
    /// The device id of a phone's public key.
    #[must_use]
    pub fn of(phone_public: &[u8; 32]) -> PhoneId {
        let mut out = [0u8; 8];
        out.copy_from_slice(&noise::blake2s(phone_public)[..8]);
        PhoneId(out)
    }

    /// The id as 16 hex characters, as in the source name `phone:<device id>`.
    #[must_use]
    pub fn to_hex(&self) -> String {
        hex(&self.0)
    }
}

impl fmt::Display for PhoneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// A phone's device id as 16 hex characters.
#[must_use]
pub fn device_id(phone_public: &[u8; 32]) -> String {
    PhoneId::of(phone_public).to_hex()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 15)] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_holds_the_private_key() {
        let mut private = [0u8; 32];
        for (i, b) in private.iter_mut().enumerate() {
            *b = 0xA0 + i as u8;
        }
        let identity = Identity::from_private(private);
        let text = format!("{identity:?}");
        assert!(text.starts_with("Identity(key id "));
        assert!(!text.contains(&hex(&private)));
        assert!(!text.contains(&hex(&private[..4])));
        assert!(!text.contains(&hex(&identity.public())));
    }

    #[test]
    fn constant_time_eq_compares() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn generate_uses_the_callers_bytes() {
        let mut random = |out: &mut [u8]| {
            for (i, b) in out.iter_mut().enumerate() {
                *b = i as u8;
            }
        };
        let identity = Identity::generate(&mut random);
        let mut expected = [0u8; 32];
        for (i, b) in expected.iter_mut().enumerate() {
            *b = i as u8;
        }
        assert_eq!(identity.private_bytes(), expected);
        assert_eq!(identity.public(), Identity::from_private(expected).public());
    }

    #[test]
    fn a_secret_is_overwritten_when_dropped_and_never_printed() {
        let mut secret = std::mem::ManuallyDrop::new(Secret([0x5au8; 32]));
        assert_eq!(format!("{:?}", *secret), "(secret)");
        // SAFETY: dropped exactly once; the storage stays alive in the `ManuallyDrop`, and a
        // byte array is still plain bytes after its owner's `Drop` has run.
        unsafe { std::mem::ManuallyDrop::drop(&mut secret) };
        assert_eq!(secret.0, [0u8; 32]);

        let identity = Identity::from_private([7u8; 32]);
        assert!(!format!("{identity:?}").contains("07, 07") && !format!("{identity:?}").contains("0707"));
        assert!(constant_time_eq(&[1, 2, 3], &[1, 2, 3]));
        assert!(!constant_time_eq(&[1, 2, 3], &[1, 2, 4]) && !constant_time_eq(&[1, 2], &[1, 2, 3]));
    }
}
