//! v1 (big endian): HJVLT | version | Argon2id m,t,p (3 x u32) | salt | nonce
//! | ciphertext | tag. The entire header is AAD. Plaintext: u16 count, then
//! (u8 reference length, u16 value length, reference, raw value) per record.

use super::{Result, VaultError};
use argon2::{Algorithm, Argon2, Block, Params, Version};
use chacha20poly1305::{
    aead::{AeadInPlace, KeyInit},
    Key, XChaCha20Poly1305, XNonce,
};
use hajimi_core::{
    crypto::{NONCE_LEN, SALT_LEN, TAG_LEN},
    validate_secret_ref, Zeroizing, MAX_SECRET_REF_LEN,
};
use std::collections::BTreeMap;

// One fixed profile per version. Never pass unauthenticated costs to Argon2.
const V1_COST: [u32; 3] = [65_536, 3, 1];
const SALT_START: usize = 18;
const NONCE_START: usize = SALT_START + SALT_LEN;
const HEADER_LEN: usize = NONCE_START + NONCE_LEN;
const MAX_ENTRIES: usize = 256;
const MAX_VALUE_BYTES: usize = 2560;
const MAX_PLAIN_BYTES: usize = 2 + MAX_ENTRIES * (3 + MAX_SECRET_REF_LEN + MAX_VALUE_BYTES);
pub(super) const MAX_FILE_BYTES: usize = HEADER_LEN + TAG_LEN + MAX_PLAIN_BYTES;

type Entries<'a> = BTreeMap<&'a str, &'a [u8]>;

pub(super) fn decode(plain: &[u8]) -> Result<Entries<'_>> {
    if plain.len() > MAX_PLAIN_BYTES {
        return Err(VaultError::TooLarge);
    }
    let (count, mut remaining) = plain
        .split_first_chunk::<2>()
        .ok_or(VaultError::InvalidFormat)?;
    let count = usize::from(u16::from_be_bytes(*count));
    if count > MAX_ENTRIES {
        return Err(VaultError::TooLarge);
    }
    let mut entries = Entries::new();
    for _ in 0..count {
        let (&[id_len, hi, lo], rest) = remaining
            .split_first_chunk()
            .ok_or(VaultError::InvalidFormat)?;
        let id_len = usize::from(id_len);
        let value_len = usize::from(u16::from_be_bytes([hi, lo]));
        if id_len > MAX_SECRET_REF_LEN || value_len > MAX_VALUE_BYTES {
            return Err(VaultError::TooLarge);
        }
        let (id, rest) = rest
            .split_at_checked(id_len)
            .ok_or(VaultError::InvalidFormat)?;
        let (value, rest) = rest
            .split_at_checked(value_len)
            .ok_or(VaultError::InvalidFormat)?;
        let id = std::str::from_utf8(id).map_err(|_| VaultError::InvalidFormat)?;
        if validate_secret_ref(id).is_err() || entries.insert(id, value).is_some() {
            return Err(VaultError::InvalidFormat);
        }
        remaining = rest;
    }
    if !remaining.is_empty() {
        return Err(VaultError::InvalidFormat);
    }
    Ok(entries)
}

fn prefix() -> [u8; SALT_START] {
    let mut out = [0; SALT_START];
    out[..6].copy_from_slice(b"HJVLT\x01");
    for (slot, value) in out[6..].as_chunks_mut::<4>().0.iter_mut().zip(V1_COST) {
        *slot = value.to_be_bytes();
    }
    out
}

pub(super) struct Cipher {
    key: Zeroizing<Vec<u8>>,
    salt: [u8; SALT_LEN],
}

impl Cipher {
    fn derive(password: &[u8], salt: [u8; SALT_LEN]) -> Result<Self> {
        let [memory, passes, lanes] = V1_COST;
        let params =
            Params::new(memory, passes, lanes, Some(32)).map_err(|_| VaultError::Crypto)?;
        let mut blocks = Zeroizing::new(vec![Block::default(); params.block_count()]);
        let mut key = Zeroizing::new(vec![0; 32]);
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into_with_memory(password, &salt, &mut key, &mut *blocks)
            .map_err(|_| VaultError::Crypto)?;
        Ok(Self { key, salt })
    }

    pub(super) fn new(password: &[u8]) -> Result<Self> {
        let mut salt = [0; SALT_LEN];
        getrandom::fill(&mut salt).map_err(|_| VaultError::Crypto)?;
        Self::derive(password, salt)
    }

    pub(super) fn open(password: &[u8], bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err(VaultError::TooLarge);
        }
        if bytes.len() < HEADER_LEN + TAG_LEN + 2 || !bytes.starts_with(b"HJVLT") {
            return Err(VaultError::InvalidFormat);
        }
        if bytes[5] != 1 {
            return Err(VaultError::UnsupportedVersion);
        }
        if !bytes.starts_with(&prefix()) {
            return Err(VaultError::InvalidFormat);
        }
        let mut salt = [0; SALT_LEN];
        salt.copy_from_slice(&bytes[SALT_START..NONCE_START]);
        let cipher = Self::derive(password, salt)?;
        decode(&cipher.decrypt(bytes)?)?;
        Ok(cipher)
    }

    pub(super) fn seal(&self, entries: &Entries<'_>) -> Result<Vec<u8>> {
        if entries.len() > MAX_ENTRIES {
            return Err(VaultError::TooLarge);
        }
        let mut size = 2;
        for (id, value) in entries {
            if id.len() > MAX_SECRET_REF_LEN || value.len() > MAX_VALUE_BYTES {
                return Err(VaultError::TooLarge);
            }
            size += 3 + id.len() + value.len();
        }
        let mut header = [0; HEADER_LEN];
        header[..SALT_START].copy_from_slice(&prefix());
        header[SALT_START..NONCE_START].copy_from_slice(&self.salt);
        getrandom::fill(&mut header[NONCE_START..]).map_err(|_| VaultError::Crypto)?;
        // Reserve the tag too: no reallocations leaving a plaintext copy behind.
        let mut payload = Zeroizing::new(Vec::with_capacity(size + TAG_LEN));
        payload.extend_from_slice(&(entries.len() as u16).to_be_bytes());
        for (id, value) in entries {
            payload.push(id.len() as u8);
            payload.extend_from_slice(&(value.len() as u16).to_be_bytes());
            payload.extend_from_slice(id.as_bytes());
            payload.extend_from_slice(value);
        }
        XChaCha20Poly1305::new(Key::from_slice(&self.key))
            .encrypt_in_place(
                XNonce::from_slice(&header[NONCE_START..]),
                &header,
                &mut *payload,
            )
            .map_err(|_| VaultError::Crypto)?;
        Ok([header.as_slice(), payload.as_slice()].concat())
    }

    pub(super) fn decrypt(&self, bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        let (header, payload) = bytes
            .split_at_checked(HEADER_LEN)
            .ok_or(VaultError::InvalidFormat)?;
        let mut plain = Zeroizing::new(payload.to_vec());
        XChaCha20Poly1305::new(Key::from_slice(&self.key))
            .decrypt_in_place(
                XNonce::from_slice(&header[NONCE_START..]),
                header,
                &mut *plain,
            )
            .map_err(|_| VaultError::Authentication)?;
        Ok(plain)
    }
}
