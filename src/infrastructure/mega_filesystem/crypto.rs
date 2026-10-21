//! MEGA の暗号部品（#2536）。HTTP を含まない純関数だけを置く。
//!
//! 仕様の一次資料は MEGA SDK（C++）のソースで、各関数の doc に対応箇所を書く。参照した
//! ファイルは `src/crypto/cryptopp.cpp`・`src/utils.cpp`・`src/megaclient.cpp`・`src/node.cpp`・
//! `src/transferslot.cpp`。SDK のバイト列は**メモリ上のバイト順**で定義されている点に注意
//! （例: 64bit の `ctriv` はリトルエンディアンで置かれる）。本モジュールは常にバイト列で扱う。
//!
//! 不正な入力は `AppError` で返し、panic しない（サーバー応答・復号結果は信頼できない）。

use aes::Aes128;
use aes::cipher::block_padding::NoPadding;
use aes::cipher::{
    BlockCipherDecrypt, BlockCipherEncrypt, BlockModeDecrypt, BlockModeEncrypt, KeyInit, KeyIvInit,
    StreamCipher, StreamCipherSeek,
};
use base64::Engine as _;
use num_bigint::BigUint;
use sha2::Sha512;

use crate::domain::error::AppError;

type Result<T> = std::result::Result<T, AppError>;

/// AES のブロック長（バイト）。
const BLOCK: usize = 16;
/// 128 KiB。チャンク境界の基本単位（SDK の `ChunkedHash::SEGSIZE`）。
const SEGSIZE: u64 = 131_072;
/// v1 の `prepare_key` の初期ブロック（SDK `MegaClient::pw_key`）。
const PW_KEY_V1_INIT: [u8; 16] = [
    0x93, 0xC4, 0x67, 0xE3, 0x7D, 0xB0, 0xC7, 0xA4, 0xD1, 0xBE, 0x3F, 0x81, 0x01, 0x52, 0xCB, 0x56,
];

/// 暗号入力の不正（長さ・形式）を表すエラー。`AppError` に専用バリアントは足さない。
fn invalid(message: impl Into<String>) -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        message.into(),
    ))
}

// ---------------------------------------------------------------------------------------------
// AES（ECB / CBC / CTR）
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

/// AES-128-ECB で暗号化する（`SymmCipher::ecb_encrypt`）。`data` は 16 の倍数でなければならない。
pub fn aes_ecb_encrypt(key: &[u8; 16], data: &mut [u8]) -> Result<()> {
    check_block_multiple(data.len())?;
    let cipher = Aes128::new(key.into());
    for block in data.chunks_exact_mut(BLOCK) {
        cipher.encrypt_block(block.try_into().map_err(|_| invalid("block"))?);
    }
    Ok(())
}

/// AES-128-ECB で復号する（`SymmCipher::ecb_decrypt`）。`data` は 16 の倍数でなければならない。
pub fn aes_ecb_decrypt(key: &[u8; 16], data: &mut [u8]) -> Result<()> {
    check_block_multiple(data.len())?;
    let cipher = Aes128::new(key.into());
    for block in data.chunks_exact_mut(BLOCK) {
        cipher.decrypt_block(block.try_into().map_err(|_| invalid("block"))?);
    }
    Ok(())
}

/// AES-128-CBC（IV は 16 バイトのゼロ・パディングなし）で暗号化する
/// （`SymmCipher::cbc_encrypt` / `zeroiv`）。`data` は 16 の倍数でなければならない。
pub fn aes_cbc_encrypt_zero_iv(key: &[u8; 16], data: &mut [u8]) -> Result<()> {
    check_block_multiple(data.len())?;
    let len = data.len();
    cbc::Encryptor::<Aes128>::new(key.into(), &[0u8; BLOCK].into())
        .encrypt_padded::<NoPadding>(data, len)
        .map_err(|_| invalid("CBC encrypt"))?;
    Ok(())
}

/// AES-128-CBC（IV は 16 バイトのゼロ・パディングなし）で復号する。`data` は 16 の倍数。
pub fn aes_cbc_decrypt_zero_iv(key: &[u8; 16], data: &mut [u8]) -> Result<()> {
    check_block_multiple(data.len())?;
    cbc::Decryptor::<Aes128>::new(key.into(), &[0u8; BLOCK].into())
        .decrypt_padded::<NoPadding>(data)
        .map_err(|_| invalid("CBC decrypt"))?;
    Ok(())
}

/// AES-128-CTR を `pos`（ファイル先頭からのバイト位置）に対して適用する。暗号化と復号は同じ操作。
///
/// カウンタブロックは `nonce(8) || BE64(pos / 16)`（SDK `SymmCipher::ctr_crypt`、`ctriv` を
/// そのままメモリ順に置き、続く 8 バイトにブロック番号を `setint64` = ビッグエンディアンで置く）。
/// SDK は `pos` が 16 の倍数であることを assert するが、範囲読み出しでは境界が揃わないため、
/// ブロック内オフセット（`pos % 16`）ぶんキーストリームを読み飛ばして扱う。
pub fn aes_ctr_apply(key: &[u8; 16], nonce: &[u8; 8], pos: u64, data: &mut [u8]) {
    let mut iv = [0u8; BLOCK];
    iv[..8].copy_from_slice(nonce);
    iv[8..].copy_from_slice(&(pos / BLOCK as u64).to_be_bytes());
    let mut cipher = ctr::Ctr128BE::<Aes128>::new(key.into(), &iv.into());
    cipher.seek(pos % BLOCK as u64);
    cipher.apply_keystream(data);
}

// ---------------------------------------------------------------------------------------------
// 鍵導出（v1 / v2）
// ---------------------------------------------------------------------------------------------

/// アカウント v2 の鍵導出（`MegaClient::login2` / `PKCS5_PBKDF2_HMAC<SHA512>`、100000 回・32 バイト）。
///
/// 戻り値は `(password_key, user_hash_raw)`。前半 16 バイトがパスワード鍵（マスター鍵の復号用）、
/// 後半 16 バイトが**ハッシュせずそのまま**ログインの `uh`（base64url）の素材になる。
pub fn derive_v2(password: &[u8], salt: &[u8]) -> ([u8; 16], [u8; 16]) {
    let mut derived = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha512>(password, salt, 100_000, &mut derived);
    let mut password_key = [0u8; 16];
    let mut user_hash = [0u8; 16];
    password_key.copy_from_slice(&derived[..16]);
    user_hash.copy_from_slice(&derived[16..]);
    (password_key, user_hash)
}

/// パスワード（UTF-8）を v1 の `prepare_key` へ渡すバイト列へ変換する
/// （`MegaClient::utf8_to_a32forjs`）。
///
/// Web クライアントが UTF-16 の文字列を 32bit 要素へ詰める方法と**後方互換のため**同じ癖を持つ:
/// UTF-16 コード単位（BMP 外はサロゲートペア）を 1 つずつ、`j` 番目を語 `j / 4` の
/// ビッグエンディアン位置 `24 - (j % 4) * 8` へ **OR で重ねる**（8bit に切り詰めない）。
/// 非 ASCII ではこのため隣のバイトに上位ビットが混ざるが、それが正しい（SDK と一致させる）。
/// ASCII だけなら元のバイト列そのまま。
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

/// アカウント v1 の `prepare_key`（`MegaClient::pw_key`）。`password` は
/// [`utf8_to_a32_for_js`] の出力。パスワードを 16 バイトずつ AES 鍵とし、初期ブロックを
/// 65536 周、全鍵で順に ECB 暗号化する。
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

/// v1 のログイン用ハッシュ（`MegaClient::stringhash64`）。`email_lower` は**小文字化済み**の
/// メールアドレス、`key` は [`prepare_key_v1`] の結果。戻り値の 8 バイトを base64url して `uh` にする。
///
/// 手順は SDK の `stringhash` と 1 対 1: 先頭から 16 バイトずつ XOR で畳み（最後の端数はゼロ埋め）、
/// `key` で 16384 回 ECB 暗号化し、`hash[4..8] = hash[8..12]` として先頭 8 バイトを返す。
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
// RSA（MPI 読み出しと CRT による生復号）
// ---------------------------------------------------------------------------------------------

/// RSA 秘密鍵の素因数分解形（`AsymmCipher` の `PRIV_P / PRIV_Q / PRIV_D / PRIV_U`）。
///
/// `u` は **`p^-1 mod q`**（SDK `decodeintarray` が u を欠いた鍵で `p.InverseMod(q)` と補う定義と、
/// `rsadecrypt` の `((xq - xp) * u) % q` が一致する）。`q^-1 mod p` ではない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RsaPrivateKey {
    pub p: BigUint,
    pub q: BigUint,
    pub d: BigUint,
    pub u: BigUint,
}

/// MPI を 1 つ読む: 2 バイトのビッグエンディアンのビット長 + 本体 `(bits + 7) / 8` バイト
/// （`AsymmCipher::decodeintarray`）。`(値, 消費バイト数)` を返す。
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

/// MPI を符号化する（テストと将来の公開鍵・`csid` 構築用）。
pub fn encode_mpi(value: &BigUint) -> Vec<u8> {
    let bits = value.bits();
    let mut out = Vec::with_capacity(2 + (bits as usize).div_ceil(8));
    out.extend_from_slice(&(bits as u16).to_be_bytes());
    if bits > 0 {
        out.extend_from_slice(&value.to_bytes_be());
    }
    out
}

/// 復号済みの `privk`（`[p, q, d, u]` の MPI 4 つ。末尾の AES パディングは無視）から鍵を読む。
/// `p` / `q` が 2 未満（0 除算になる）なら Err。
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

/// `csid`（MPI）を RSA の生復号（パディング無し・CRT）する（`AsymmCipher::decrypt` / `rsadecrypt`）。
///
/// 戻り値は復号値のビッグエンディアン。SDK と同じく `max(|p| + |q| - 2, 復号値の長さ)` バイトへ
/// **左をゼロ埋めした固定幅**にする（`decrypt` が先頭から `numbytes` を取り出すため。先頭 43 バイトが
/// セッション ID）。
///
/// CRT は SDK どおり `xp = c^(d mod (p-1)) mod p`、`xq = c^(d mod (q-1)) mod q`、
/// `h = ((xq - xp) * u) mod q`、`m = h * p + xp`。SDK は `xp > xq` のとき `q - ((xp - xq) * u mod q)` と
/// 書くが、剰余が 0 だと `q`（本来は 0）になる端の誤りがあるので、`h` は `mod q` で正規化して求める
/// （それ以外は同じ値）。
pub fn rsa_raw_decrypt_csid(key: &RsaPrivateKey, csid_mpi: &[u8]) -> Result<Vec<u8>> {
    let (c, _) = read_mpi(csid_mpi)?;
    let one = BigUint::from(1u8);
    let xp = (&c % &key.p).modpow(&(&key.d % (&key.p - &one)), &key.p);
    let xq = (&c % &key.q).modpow(&(&key.d % (&key.q - &one)), &key.q);
    let h = if xp > xq {
        // q - ((xp - xq) * u mod q)、ただし 0 のときは 0。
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

/// 復号した `csid` の先頭 43 バイトを取り出す（セッション ID の素。`MegaClient` が `csid` 復号後に
/// 先頭 43 バイトを `sid` とする）。`u`（ユーザーハンドル）との照合はクライアント側の仕事。
pub fn sid_from_csid(decrypted: &[u8]) -> Result<[u8; 43]> {
    decrypted
        .get(..43)
        .and_then(|head| <[u8; 43]>::try_from(head).ok())
        .ok_or_else(|| invalid("decrypted csid is shorter than 43 bytes"))
}

// ---------------------------------------------------------------------------------------------
// ファイル鍵
// ---------------------------------------------------------------------------------------------

/// ファイルノード鍵（32 バイト）を分解したもの（SDK `FileNodeKey`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileKey {
    /// 実際の AES-128 鍵。
    pub aes_key: [u8; 16],
    /// CTR のノンス（`ctriv`）。
    pub nonce: [u8; 8],
    /// 内容全体の condensed MAC（メタ MAC。[`condense_macs`] の結果）。
    pub meta_mac: [u8; 8],
}

/// 32 バイトのファイルノード鍵を分解する。先頭 16 バイトは `aes_key ^ (nonce || meta_mac)` で、
/// 続く 16 バイトが `nonce(8) || meta_mac(8)`（`SymmCipher::setkey` の type 0 =
/// `xorblock(newkey + 16, key)`）。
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

/// ファイルノード鍵を 32 バイトへ組み立てる（`TransferSlot` のアップロード完了時の組み立て:
/// `key = transferkey`、`iv = ctriv`、`crc = macsmac`、`xorblock(iv_bytes, key)`）。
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
// 属性（ノード名など）
// ---------------------------------------------------------------------------------------------

/// ノード属性を復号して JSON にする（`Node::decryptattr`）。AES-CBC（ゼロ IV）で復号した平文は
/// `MEGA{...}` + ゼロ詰めで、`MEGA` の接頭辞を確かめ、末尾のゼロを除いて JSON として読む。
///
/// 接頭辞が無い（鍵違い・破損）・長さが不正・JSON でない場合は Err。名前（`n`）が無い JSON も Ok
/// （名前の有無は呼び出し側が決める）。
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

/// 属性（JSON オブジェクト）を暗号化する（`MegaClient::makeattr`）。`MEGA` + JSON を 16 の倍数まで
/// ゼロで埋め、AES-CBC（ゼロ IV）で暗号化する。
pub fn encrypt_attributes(key: &[u8; 16], attributes: &serde_json::Value) -> Vec<u8> {
    let mut buf = b"MEGA".to_vec();
    // `Value` のシリアライズは失敗しない（キーは常に文字列）。
    buf.extend_from_slice(&serde_json::to_vec(attributes).unwrap_or_else(|_| b"{}".to_vec()));
    buf.resize(buf.len().div_ceil(BLOCK) * BLOCK, 0);
    // 長さは上で 16 の倍数にしてあるので Err にならない。
    let _ = aes_cbc_encrypt_zero_iv(key, &mut buf);
    buf
}

// ---------------------------------------------------------------------------------------------
// MAC・チャンク境界
// ---------------------------------------------------------------------------------------------

/// 1 チャンク分の CBC-MAC（`SymmCipher::ctr_crypt` の `mac` / `initmac`）。
///
/// 初期値は `nonce || nonce`（**チャンクごと**。`pos` に依らない）。`plaintext`（暗号化前の内容）を
/// 16 バイトずつ XOR → AES-ECB 暗号化で畳み、最後の端数ブロックはゼロ埋めする。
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

/// チャンク MAC の列を 1 つのメタ MAC に畳む（`chunkmac_map::macsmac`）。
///
/// `mac = 0` から、チャンク順に `mac = AES_ECB(mac ^ chunk_mac)`。最後に 16 バイトを
/// `m[0] ^= m[1]; m[1] = m[2] ^ m[3]`（32bit 語単位）で 8 バイトへ縮め、先頭 8 バイトを返す。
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

/// ファイルをチャンクへ分ける境界 `(開始位置, 長さ)` の列（`ChunkedHash::chunkfloor` / `chunkceil`）。
///
/// 128 KiB から 128 KiB ずつ増やして 8 個（128K, 256K, …, 1M。合計 4.5 MiB）、以降は 1 MiB 固定。
/// 最後は `size` で切る。`size == 0` は空。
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

/// base64url（`-_`・パディング無し）へ符号化する（MEGA の `Base64::btoa`）。
pub fn b64_encode(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

/// base64url を復号する。SDK の `Base64::atob` と同じく標準形（`+/`）と末尾の `=` も受け付ける。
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
