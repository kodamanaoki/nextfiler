//! The cryptographic parts of MEGA (#2536). Holds only pure functions that involve no HTTP.
//!
//! The primary source of the specification is the source of the MEGA SDK (C++), and the doc of each
//! function records the corresponding place. The files consulted are `src/crypto/cryptopp.cpp`,
//! `src/utils.cpp`, `src/megaclient.cpp`, `src/node.cpp` and `src/transferslot.cpp`. Note that the
//! SDK's byte sequences are defined in **in-memory byte order** (for example, the 64-bit `ctriv` is
//! laid out little-endian). This module always works with byte sequences.
//!
//! Invalid input is returned as an `AppError` and does not panic (server responses and decryption
//! results cannot be trusted).

use aes::Aes128;
use aes::cipher::block_padding::NoPadding;
use aes::cipher::{
    BlockCipherDecrypt, BlockCipherEncrypt, BlockModeDecrypt, BlockModeEncrypt, KeyInit, KeyIvInit,
    StreamCipher, StreamCipherSeek,
};
use base64::Engine as _;
use num_bigint::BigUint;
use sha2::Sha512;

use crate::domain::error::{AppError, ErrorDetail};

type Result<T> = std::result::Result<T, AppError>;

/// The AES block length (in bytes).
const BLOCK: usize = 16;
/// 128 KiB. The basic unit of chunk boundaries (the SDK's `ChunkedHash::SEGSIZE`).
const SEGSIZE: u64 = 131_072;
/// The initial block of v1's `prepare_key` (the SDK's `MegaClient::pw_key`).
const PW_KEY_V1_INIT: [u8; 16] = [
    0x93, 0xC4, 0x67, 0xE3, 0x7D, 0xB0, 0xC7, 0xA4, 0xD1, 0xBE, 0x3F, 0x81, 0x01, 0x52, 0xCB, 0x56,
];

/// An error representing invalid cryptographic input (length, format). No dedicated variant is
/// added to `AppError`.
fn invalid(message: impl Into<String>) -> AppError {
    AppError::Io(
        ErrorDetail::with_diagnostic("error-detail-mega-integrity", message)
            .into_io(std::io::ErrorKind::InvalidData),
    )
}

// ---------------------------------------------------------------------------------------------
// AES (ECB / CBC / CTR)
// ---------------------------------------------------------------------------------------------

fn check_block_multiple(len: usize) -> Result<()> {
    if len.is_multiple_of(BLOCK) {
        Ok(())
    } else {
        Err(invalid(format!(
            "length {len} is not a multiple of the AES block size"
        )))
    }
}

/// Encrypts with AES-128-ECB (`SymmCipher::ecb_encrypt`). `data` must be a multiple of 16.
pub fn aes_ecb_encrypt(key: &[u8; 16], data: &mut [u8]) -> Result<()> {
    check_block_multiple(data.len())?;
    let cipher = Aes128::new(key.into());
    for block in data.as_chunks_mut::<BLOCK>().0 {
        cipher.encrypt_block(block.into());
    }
    Ok(())
}

/// Decrypts with AES-128-ECB (`SymmCipher::ecb_decrypt`). `data` must be a multiple of 16.
pub fn aes_ecb_decrypt(key: &[u8; 16], data: &mut [u8]) -> Result<()> {
    check_block_multiple(data.len())?;
    let cipher = Aes128::new(key.into());
    for block in data.as_chunks_mut::<BLOCK>().0 {
        cipher.decrypt_block(block.into());
    }
    Ok(())
}

/// Encrypts with AES-128-CBC (the IV is 16 zero bytes, no padding)
/// (`SymmCipher::cbc_encrypt` / `zeroiv`). `data` must be a multiple of 16.
pub fn aes_cbc_encrypt_zero_iv(key: &[u8; 16], data: &mut [u8]) -> Result<()> {
    check_block_multiple(data.len())?;
    let len = data.len();
    cbc::Encryptor::<Aes128>::new(key.into(), &[0u8; BLOCK].into())
        .encrypt_padded::<NoPadding>(data, len)
        .map_err(|_| invalid("CBC encrypt"))?;
    Ok(())
}

/// Decrypts with AES-128-CBC (the IV is 16 zero bytes, no padding). `data` is a multiple of 16.
pub fn aes_cbc_decrypt_zero_iv(key: &[u8; 16], data: &mut [u8]) -> Result<()> {
    check_block_multiple(data.len())?;
    cbc::Decryptor::<Aes128>::new(key.into(), &[0u8; BLOCK].into())
        .decrypt_padded::<NoPadding>(data)
        .map_err(|_| invalid("CBC decrypt"))?;
    Ok(())
}

/// Applies AES-128-CTR at `pos` (the byte position from the start of the file). Encryption and
/// decryption are the same operation.
///
/// The counter block is `nonce(8) || BE64(pos / 16)` (the SDK's `SymmCipher::ctr_crypt`: `ctriv` is
/// laid out as is in memory order, and the block number goes in the following 8 bytes with
/// `setint64` = big-endian). The SDK asserts that `pos` is a multiple of 16, but a range read has
/// unaligned boundaries, so the keystream is skipped by the in-block offset (`pos % 16`).
pub fn aes_ctr_apply(key: &[u8; 16], nonce: &[u8; 8], pos: u64, data: &mut [u8]) {
    let mut iv = [0u8; BLOCK];
    iv[..8].copy_from_slice(nonce);
    iv[8..].copy_from_slice(&(pos / BLOCK as u64).to_be_bytes());
    let mut cipher = ctr::Ctr128BE::<Aes128>::new(key.into(), &iv.into());
    cipher.seek(pos % BLOCK as u64);
    cipher.apply_keystream(data);
}

// ---------------------------------------------------------------------------------------------
// Key derivation (v1 / v2)
// ---------------------------------------------------------------------------------------------

/// Key derivation for account v2 (`MegaClient::login2` / `PKCS5_PBKDF2_HMAC<SHA512>`, 100000
/// iterations, 32 bytes).
///
/// The return value is `(password_key, user_hash_raw)`. The first 16 bytes are the password key (for
/// decrypting the master key), and the last 16 bytes become, **as they are without hashing**, the
/// material of the sign-in `uh` (base64url).
pub fn derive_v2(password: &[u8], salt: &[u8]) -> ([u8; 16], [u8; 16]) {
    let mut derived = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha512>(password, salt, 100_000, &mut derived);
    let mut password_key = [0u8; 16];
    let mut user_hash = [0u8; 16];
    password_key.copy_from_slice(&derived[..16]);
    user_hash.copy_from_slice(&derived[16..]);
    (password_key, user_hash)
}

/// Converts a password (UTF-8) into the byte sequence handed to v1's `prepare_key`
/// (`MegaClient::utf8_to_a32forjs`).
///
/// It has the same quirk as the way the web client packs a UTF-16 string into 32-bit elements,
/// **for backward compatibility**: each UTF-16 code unit (surrogate pairs outside the BMP), the
/// `j`-th one is **OR-ed on top** at the big-endian position `24 - (j % 4) * 8` of word `j / 4` (it
/// is not truncated to 8 bits). For that reason, with non-ASCII the upper bits get mixed into the
/// neighboring byte, but that is correct (it matches the SDK). With ASCII only, it is the original
/// byte sequence as is.
pub fn utf8_to_a32_for_js(password: &str) -> Vec<u8> {
    let units: Vec<u16> = password.encode_utf16().collect();
    let mut words = vec![0u32; units.len().div_ceil(4)];
    for (j, unit) in units.iter().enumerate() {
        let shift = 24 - (j % 4) * 8;
        words[j / 4] |= u32::from(*unit) << shift;
    }
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
    bytes.truncate(units.len());
    bytes
}

/// The `prepare_key` of account v1 (`MegaClient::pw_key`). `password` is the output of
/// [`utf8_to_a32_for_js`]. It takes the password 16 bytes at a time as AES keys, and ECB-encrypts
/// the initial block with all the keys in turn, for 65536 rounds.
pub fn prepare_key_v1(password: &[u8]) -> [u8; 16] {
    let ciphers: Vec<Aes128> = password
        .chunks(BLOCK)
        .map(|chunk| {
            let mut key = [0u8; BLOCK];
            key[..chunk.len()].copy_from_slice(chunk);
            Aes128::new((&key).into())
        })
        .collect();
    let mut block = aes::Block::from(PW_KEY_V1_INIT);
    for _ in 0..65_536 {
        for cipher in &ciphers {
            cipher.encrypt_block(&mut block);
        }
    }
    block.into()
}

/// The sign-in hash of v1 (`MegaClient::stringhash64`). `email_lower` is the **already lowercased**
/// email address, and `key` is the result of [`prepare_key_v1`]. The 8 bytes returned are
/// base64url-encoded to make `uh`.
///
/// The steps correspond one to one with the SDK's `stringhash`: fold 16 bytes at a time from the
/// start with XOR (the last fragment is zero-padded), ECB-encrypt 16384 times with `key`, and return
/// the first 8 bytes as `hash[4..8] = hash[8..12]`.
pub fn stringhash64(email_lower: &str, key: &[u8; 16]) -> [u8; 8] {
    let bytes = email_lower.as_bytes();
    let mut hash = [0u8; BLOCK];
    for chunk in bytes.chunks(BLOCK) {
        for (h, b) in hash.iter_mut().zip(chunk) {
            *h ^= b;
        }
    }
    let cipher = Aes128::new(key.into());
    let mut block = aes::Block::from(hash);
    for _ in 0..16_384 {
        cipher.encrypt_block(&mut block);
    }
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&block[..4]);
    out[4..].copy_from_slice(&block[8..12]);
    out
}

// ---------------------------------------------------------------------------------------------
// RSA (reading MPIs and raw decryption by CRT)
// ---------------------------------------------------------------------------------------------

/// The prime-factorized form of an RSA private key (`PRIV_P / PRIV_Q / PRIV_D / PRIV_U` of
/// `AsymmCipher`).
///
/// `u` is **`p^-1 mod q`** (this matches the definition by which the SDK's `decodeintarray`
/// supplies `p.InverseMod(q)` for a key lacking u, and `rsadecrypt`'s `((xq - xp) * u) % q`). It is
/// not `q^-1 mod p`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RsaPrivateKey {
    pub p: BigUint,
    pub q: BigUint,
    pub d: BigUint,
    pub u: BigUint,
}

/// Reads one MPI: a 2-byte big-endian bit length + the body of `(bits + 7) / 8` bytes
/// (`AsymmCipher::decodeintarray`). Returns `(value, bytes consumed)`.
fn read_mpi(data: &[u8]) -> Result<(BigUint, usize)> {
    let header = data
        .get(..2)
        .ok_or_else(|| invalid("MPI header truncated"))?;
    let bits = usize::from(u16::from_be_bytes([header[0], header[1]]));
    let len = bits.div_ceil(8);
    let body = data
        .get(2..2 + len)
        .ok_or_else(|| invalid("MPI body truncated"))?;
    Ok((BigUint::from_bytes_be(body), 2 + len))
}

/// Encodes an MPI (for tests and for building a future public key / `csid`).
pub fn encode_mpi(value: &BigUint) -> Vec<u8> {
    let bits = value.bits();
    let mut out = Vec::with_capacity(2 + (bits as usize).div_ceil(8));
    out.extend_from_slice(&(bits as u16).to_be_bytes());
    if bits > 0 {
        out.extend_from_slice(&value.to_bytes_be());
    }
    out
}

/// Reads the key from a decrypted `privk` (4 MPIs `[p, q, d, u]`; the trailing AES padding is
/// ignored). It is an Err if `p` / `q` is less than 2 (it would divide by 0).
pub fn parse_rsa_private_key(decrypted_privk: &[u8]) -> Result<RsaPrivateKey> {
    let mut rest = decrypted_privk;
    let mut ints = Vec::with_capacity(4);
    for _ in 0..4 {
        let (value, used) = read_mpi(rest)?;
        ints.push(value);
        rest = &rest[used..];
    }
    let mut it = ints.into_iter();
    let (p, q, d, u) = (
        it.next().unwrap_or_default(),
        it.next().unwrap_or_default(),
        it.next().unwrap_or_default(),
        it.next().unwrap_or_default(),
    );
    let two = BigUint::from(2u8);
    if p < two || q < two {
        return Err(invalid("RSA key has a degenerate prime"));
    }
    Ok(RsaPrivateKey { p, q, d, u })
}

/// Decrypts `csid` (an MPI) with raw RSA (no padding, CRT) (`AsymmCipher::decrypt` / `rsadecrypt`).
///
/// The return value is the big-endian decrypted value. As in the SDK, it is a **fixed width,
/// left-padded with zeros**, to `max(|p| + |q| - 2, the length of the decrypted value)` bytes
/// (because `decrypt` takes `numbytes` from the front; the first 43 bytes are the session ID).
///
/// The CRT is as in the SDK: `xp = c^(d mod (p-1)) mod p`, `xq = c^(d mod (q-1)) mod q`,
/// `h = ((xq - xp) * u) mod q`, `m = h * p + xp`. When `xp > xq` the SDK writes
/// `q - ((xp - xq) * u mod q)`, but that has an edge-case error where a remainder of 0 gives `q`
/// (which should be 0), so `h` is obtained normalized with `mod q` (otherwise it is the same value).
pub fn rsa_raw_decrypt_csid(key: &RsaPrivateKey, csid_mpi: &[u8]) -> Result<Vec<u8>> {
    let (c, _) = read_mpi(csid_mpi)?;
    let one = BigUint::from(1u8);
    let xp = (&c % &key.p).modpow(&(&key.d % (&key.p - &one)), &key.p);
    let xq = (&c % &key.q).modpow(&(&key.d % (&key.q - &one)), &key.q);
    let h = if xp > xq {
        // q - ((xp - xq) * u mod q), but 0 when that is 0.
        let r = ((&xp - &xq) * &key.u) % &key.q;
        (&key.q - r) % &key.q
    } else {
        ((&xq - &xp) * &key.u) % &key.q
    };
    let m = h * &key.p + xp;

    let bytes = m.to_bytes_be();
    let width = (key.p.to_bytes_be().len() + key.q.to_bytes_be().len())
        .saturating_sub(2)
        .max(bytes.len());
    let mut out = vec![0u8; width - bytes.len()];
    out.extend_from_slice(&bytes);
    Ok(out)
}

/// Takes out the first 43 bytes of the decrypted `csid` (the basis of the session ID; after
/// decrypting `csid`, `MegaClient` takes the first 43 bytes as `sid`). Checking it against `u` (the
/// user handle) is the client side's job.
pub fn sid_from_csid(decrypted: &[u8]) -> Result<[u8; 43]> {
    decrypted
        .get(..43)
        .and_then(|head| <[u8; 43]>::try_from(head).ok())
        .ok_or_else(|| invalid("decrypted csid is shorter than 43 bytes"))
}

// ---------------------------------------------------------------------------------------------
// File key
// ---------------------------------------------------------------------------------------------

/// A file node key (32 bytes) broken down (the SDK's `FileNodeKey`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileKey {
    /// The actual AES-128 key.
    pub aes_key: [u8; 16],
    /// The CTR nonce (`ctriv`).
    pub nonce: [u8; 8],
    /// The condensed MAC of the whole content (the meta MAC; the result of [`condense_macs`]).
    pub meta_mac: [u8; 8],
}

/// Breaks down a 32-byte file node key. The first 16 bytes are `aes_key ^ (nonce || meta_mac)`, and
/// the following 16 bytes are `nonce(8) || meta_mac(8)` (type 0 of `SymmCipher::setkey` =
/// `xorblock(newkey + 16, key)`).
pub fn unpack_file_key(packed: &[u8; 32]) -> FileKey {
    let mut aes_key = [0u8; 16];
    for (i, k) in aes_key.iter_mut().enumerate() {
        *k = packed[i] ^ packed[16 + i];
    }
    let mut nonce = [0u8; 8];
    let mut meta_mac = [0u8; 8];
    nonce.copy_from_slice(&packed[16..24]);
    meta_mac.copy_from_slice(&packed[24..32]);
    FileKey {
        aes_key,
        nonce,
        meta_mac,
    }
}

/// Assembles a file node key into 32 bytes (the assembly when a `TransferSlot` upload completes:
/// `key = transferkey`, `iv = ctriv`, `crc = macsmac`, `xorblock(iv_bytes, key)`).
pub fn pack_file_key(aes_key: &[u8; 16], nonce: &[u8; 8], meta_mac: &[u8; 8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[16..24].copy_from_slice(nonce);
    out[24..32].copy_from_slice(meta_mac);
    for i in 0..16 {
        out[i] = aes_key[i] ^ out[16 + i];
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Attributes (node names, etc.)
// ---------------------------------------------------------------------------------------------

/// Decrypts node attributes into JSON (`Node::decryptattr`). The plaintext decrypted with AES-CBC
/// (zero IV) is `MEGA{...}` + zero padding; the `MEGA` prefix is checked, the trailing zeros are
/// removed, and it is read as JSON.
///
/// It is an Err when there is no prefix (wrong key, corruption), the length is invalid, or it is not
/// JSON. JSON without a name (`n`) is also Ok (whether there is a name is decided by the caller).
pub fn decrypt_attributes(key: &[u8; 16], ciphertext: &[u8]) -> Result<serde_json::Value> {
    if ciphertext.is_empty() {
        return Err(invalid("attribute ciphertext is empty"));
    }
    let mut buf = ciphertext.to_vec();
    aes_cbc_decrypt_zero_iv(key, &mut buf)?;
    let end = buf.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
    let plain = &buf[..end];
    let json = plain
        .strip_prefix(b"MEGA")
        .filter(|rest| rest.first() == Some(&b'{'))
        .ok_or_else(|| invalid("attribute plaintext lacks the MEGA prefix"))?;
    serde_json::from_slice(json).map_err(|e| invalid(format!("attribute JSON: {e}")))
}

/// Encrypts attributes (a JSON object) (`MegaClient::makeattr`). `MEGA` + JSON is padded with zeros
/// up to a multiple of 16 and encrypted with AES-CBC (zero IV).
pub fn encrypt_attributes(key: &[u8; 16], attributes: &serde_json::Value) -> Vec<u8> {
    let mut buf = b"MEGA".to_vec();
    // Serializing a `Value` does not fail (the keys are always strings).
    buf.extend_from_slice(&serde_json::to_vec(attributes).unwrap_or_else(|_| b"{}".to_vec()));
    buf.resize(buf.len().div_ceil(BLOCK) * BLOCK, 0);
    // The length was made a multiple of 16 above, so it cannot be an Err.
    let _ = aes_cbc_encrypt_zero_iv(key, &mut buf);
    buf
}

// ---------------------------------------------------------------------------------------------
// MAC and chunk boundaries
// ---------------------------------------------------------------------------------------------

/// The CBC-MAC of one chunk (`mac` / `initmac` of `SymmCipher::ctr_crypt`).
///
/// The initial value is `nonce || nonce` (**per chunk**; independent of `pos`). `plaintext` (the
/// content before encryption) is folded 16 bytes at a time by XOR → AES-ECB encryption, and the last
/// fractional block is zero-padded.
pub fn chunk_mac(key: &[u8; 16], nonce: &[u8; 8], plaintext: &[u8]) -> [u8; 16] {
    let cipher = Aes128::new(key.into());
    let mut mac = [0u8; BLOCK];
    mac[..8].copy_from_slice(nonce);
    mac[8..].copy_from_slice(nonce);
    let mut block = aes::Block::from(mac);
    for chunk in plaintext.chunks(BLOCK) {
        for (m, b) in block.iter_mut().zip(chunk) {
            *m ^= b;
        }
        cipher.encrypt_block(&mut block);
    }
    block.into()
}

/// Folds a sequence of chunk MACs into a single meta MAC (`chunkmac_map::macsmac`).
///
/// Starting from `mac = 0`, in chunk order, `mac = AES_ECB(mac ^ chunk_mac)`. Finally the 16 bytes
/// are reduced to 8 bytes by `m[0] ^= m[1]; m[1] = m[2] ^ m[3]` (in 32-bit words), and the first 8
/// bytes are returned.
pub fn condense_macs(macs: &[[u8; 16]], key: &[u8; 16]) -> [u8; 8] {
    let cipher = Aes128::new(key.into());
    let mut block = aes::Block::default();
    for chunk_mac in macs {
        for (m, c) in block.iter_mut().zip(chunk_mac) {
            *m ^= c;
        }
        cipher.encrypt_block(&mut block);
    }
    let mut out = [0u8; 8];
    for i in 0..4 {
        out[i] = block[i] ^ block[4 + i];
        out[4 + i] = block[8 + i] ^ block[12 + i];
    }
    out
}

/// The sequence of boundaries `(start position, length)` that split a file into chunks
/// (`ChunkedHash::chunkfloor` / `chunkceil`).
///
/// Starting at 128 KiB and growing by 128 KiB for 8 chunks (128K, 256K, …, 1M; 4.5 MiB in total),
/// then fixed at 1 MiB. The last one is cut at `size`. `size == 0` is empty.
pub fn chunk_boundaries(size: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut start = 0u64;
    let mut step = 1u64;
    while start < size {
        let len = (step * SEGSIZE).min(size - start);
        out.push((start, len));
        start += len;
        if step < 8 {
            step += 1;
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// base64url
// ---------------------------------------------------------------------------------------------

/// Encodes to base64url (`-_`, no padding) (MEGA's `Base64::btoa`).
pub fn b64_encode(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

/// Decodes base64url. As with the SDK's `Base64::atob`, it also accepts the standard form (`+/`)
/// and a trailing `=`.
pub fn b64_decode(text: &str) -> Result<Vec<u8>> {
    let normalized: String = text
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            other => other,
        })
        .collect();
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(normalized)
        .map_err(|e| invalid(format!("base64: {e}")))
}

#[cfg(test)]
#[path = "crypto_tests.rs"]
mod tests;
