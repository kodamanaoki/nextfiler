//! `crypto` のテスト。
//!
//! 期待値の出所は各テストのコメントに書く。**自分の実装で計算した値は期待値にしない**
//! （循環参照になる）。SDK の公式単体テストにある既知値、Python 標準ライブラリ `hashlib` などの
//! 独立実装、SDK の定義から手で導いた値、参考実装 mega-rs のテスト値、のいずれか。

use num_bigint::BigUint;

use super::*;

fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s).expect("テストの 16 進文字列")
}

fn big(s: &str) -> BigUint {
    BigUint::parse_bytes(s.as_bytes(), 16).expect("テストの 16 進数")
}

/// SDK `Crypto_test.cpp` の `CtrCrypt_RegressionVectors` のキー（`0f 0e … 00`）。
const SDK_KEY: [u8; 16] = [
    0x0f, 0x0e, 0x0d, 0x0c, 0x0b, 0x0a, 0x09, 0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x00,
];

/// 同テストの `ctriv = 0x0102030405060708ULL`。SDK は `MemAccess::set<int64_t>` でリトルエンディアンの
/// メモリ順に置くので、バイト列は `08 07 … 01`。
fn sdk_nonce() -> [u8; 8] {
    0x0102_0304_0506_0708u64.to_le_bytes()
}

// ---------------------------------------------------------------------------------------------
// AES
// ---------------------------------------------------------------------------------------------

/// 出所: SDK `Crypto_test.cpp` `CtrCrypt_RegressionVectors` の Case 1〜5（暗号文と MAC）。
/// Case 3 は pos = 64（MAC の初期値は pos に依らず `nonce||nonce`）。Case 5 は 20 バイトで、
/// 暗号文は 0 埋めした 32 バイトに対するもの・MAC は端数ブロックをゼロ埋めして畳む。
/// さらに非整列の pos で、既知の暗号文の一部だけを復号して平文の該当部分に戻ることも確かめる。
#[test]
fn ctr_matches_sdk_regression_vectors() {
    let nonce = sdk_nonce();

    // Case 1
    let plain = unhex("00112233445566778899AABBCCDDEEFF");
    let mut data = plain.clone();
    aes_ctr_apply(&SDK_KEY, &nonce, 0, &mut data);
    assert_eq!(data, unhex("74715294CD039CC2DB115C360582C4CC"));
    assert_eq!(
        chunk_mac(&SDK_KEY, &nonce, &plain).to_vec(),
        unhex("F4BB477DBF92CFF2DEA959DA9FD4F4C2")
    );

    // Case 2（3 ブロック、平文は 0,1,2,…,47）
    let plain: Vec<u8> = (0..48u8).collect();
    let ct2 = unhex(
        "746172A48D53FCB25B81FC86C552243C685504C065519247340D5FBFE7166DA6\
         41C8EFC824A89F7D798403B5A6ED9BD4",
    );
    let mut data = plain.clone();
    aes_ctr_apply(&SDK_KEY, &nonce, 0, &mut data);
    assert_eq!(data, ct2);
    assert_eq!(
        chunk_mac(&SDK_KEY, &nonce, &plain).to_vec(),
        unhex("A9166E2F3109F0CBEA56D338BEDBF895")
    );
    // 非整列の pos: 既知の暗号文を途中の位置から復号すると平文の該当部分に戻る。
    for (from, to) in [(5usize, 48usize), (17, 40), (1, 2), (47, 48)] {
        let mut part = ct2[from..to].to_vec();
        aes_ctr_apply(&SDK_KEY, &nonce, from as u64, &mut part);
        assert_eq!(part, plain[from..to], "pos={from}");
    }

    // Case 3（pos = 64）
    let plain = unhex("DEADBEEFCAFEBABE0123456789ABCDEF");
    let mut data = plain.clone();
    aes_ctr_apply(&SDK_KEY, &nonce, 64, &mut data);
    assert_eq!(data, unhex("15F9B7DBBF87D8630A28B29350FEF268"));
    assert_eq!(
        chunk_mac(&SDK_KEY, &nonce, &plain).to_vec(),
        unhex("B9C5E482138DAAC609D53C5395843F71")
    );

    // Case 4（MAC 無し）
    let mut data = unhex("AABBCCDDEEFF00112233445566778899");
    aes_ctr_apply(&SDK_KEY, &nonce, 0, &mut data);
    assert_eq!(data, unhex("DEDBBC7A67A9FAA471BBB2D8AF28A2AA"));

    // Case 5（20 バイト）。平文は 0xF0 から 1 ずつ増えるバイト（バイトで一周する）。
    let plain20: Vec<u8> = (0..20u8).map(|i| 0xF0u8.wrapping_add(i)).collect();
    let mut padded = plain20.clone();
    padded.resize(32, 0);
    aes_ctr_apply(&SDK_KEY, &nonce, 0, &mut padded);
    assert_eq!(
        padded,
        unhex("849182547DA30C42AB710C7635A2D4CC784514D0714484502C1445A4FB0B73B9")
    );
    assert_eq!(
        chunk_mac(&SDK_KEY, &nonce, &plain20).to_vec(),
        unhex("52DF319796737495C02D27F5FB80E1BD")
    );
}

/// 性質: pos = 0 から全体を処理した結果の部分列と、途中の pos から処理した結果は一致する
/// （CTR のキーストリームは位置だけで決まる）。範囲読みが使う経路。
#[test]
fn ctr_unaligned_position_equals_slice_of_aligned() {
    let key = [7u8; 16];
    let nonce = [1, 2, 3, 4, 5, 6, 7, 8];
    let plain: Vec<u8> = (0..200u32).map(|i| (i * 31 % 251) as u8).collect();
    let mut whole = plain.clone();
    aes_ctr_apply(&key, &nonce, 0, &mut whole);
    for pos in [1usize, 15, 16, 17, 31, 32, 100] {
        let mut part = plain[pos..pos + 60].to_vec();
        aes_ctr_apply(&key, &nonce, pos as u64, &mut part);
        assert_eq!(part, whole[pos..pos + 60], "pos={pos}");
    }
}

/// ECB / CBC の往復と、16 の倍数でない入力が Err（panic しない）であること。
/// CBC は定義どおり、1 ブロック目がゼロ IV の ECB と一致し、2 ブロック目が前の暗号文との XOR を
/// ECB したものになる。
#[test]
fn ecb_and_cbc_roundtrip_and_length_checks() {
    let key = [0x42u8; 16];
    let plain: Vec<u8> = (0..48u8).collect();

    let mut ecb = plain.clone();
    aes_ecb_encrypt(&key, &mut ecb).unwrap();
    assert_ne!(ecb, plain);
    aes_ecb_decrypt(&key, &mut ecb).unwrap();
    assert_eq!(ecb, plain);

    let mut cbc = plain.clone();
    aes_cbc_encrypt_zero_iv(&key, &mut cbc).unwrap();
    let mut first = plain[..16].to_vec();
    aes_ecb_encrypt(&key, &mut first).unwrap();
    assert_eq!(cbc[..16], first[..]);
    let mut second: Vec<u8> = plain[16..32]
        .iter()
        .zip(&cbc[..16])
        .map(|(a, b)| a ^ b)
        .collect();
    aes_ecb_encrypt(&key, &mut second).unwrap();
    assert_eq!(cbc[16..32], second[..]);
    aes_cbc_decrypt_zero_iv(&key, &mut cbc).unwrap();
    assert_eq!(cbc, plain);

    for bad in [1usize, 15, 17, 33] {
        let mut data = vec![0u8; bad];
        assert!(aes_ecb_encrypt(&key, &mut data).is_err(), "ecb enc {bad}");
        assert!(aes_ecb_decrypt(&key, &mut data).is_err(), "ecb dec {bad}");
        assert!(
            aes_cbc_encrypt_zero_iv(&key, &mut data).is_err(),
            "cbc enc {bad}"
        );
        assert!(
            aes_cbc_decrypt_zero_iv(&key, &mut data).is_err(),
            "cbc dec {bad}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// 鍵導出
// ---------------------------------------------------------------------------------------------

/// 出所: Python 標準ライブラリ（独立実装）。
/// `hashlib.pbkdf2_hmac('sha512', pw, salt, 100000, 32).hex()` を次の 3 組で実行した値:
/// (`hunter2-nextfiler`, `00 01 … 1f`)、(``, `salt`)、(`password`, `salt`)。
/// 前半 16 バイトがパスワード鍵、後半 16 バイトがそのまま `user_hash_raw`。
#[test]
fn pbkdf2_v2_matches_python_hashlib() {
    let salt32: Vec<u8> = (0..32u8).collect();
    let (key, uh) = derive_v2(b"hunter2-nextfiler", &salt32);
    assert_eq!(key.to_vec(), unhex("277706587b15ca7ced47ce72be630c4c"));
    assert_eq!(uh.to_vec(), unhex("cb82c6899823cb98e703a40c2787391f"));

    let (key, uh) = derive_v2(b"", b"salt");
    assert_eq!(key.to_vec(), unhex("1bc63ca74f5784597127aab8bcf8e402"));
    assert_eq!(uh.to_vec(), unhex("99d034d3875d2c96960a2d8f407b719a"));

    let (key, uh) = derive_v2(b"password", b"salt");
    assert_eq!(key.to_vec(), unhex("f5d17022c96af46c0a1dc49a58bbe654"));
    assert_eq!(uh.to_vec(), unhex("a28e98104883e4af4de974cda2c74122"));
}

/// 出所: 参考実装 mega-rs `src/utils/mod.rs` のテスト 3 本（`prepare_key_v1_8_bytes_test` /
/// `_10_bytes_test` / `_64_bytes_test`）。入力は `0, 1, 2, …`（すべて ASCII なので
/// JS 互換変換でもそのまま）。
#[test]
fn prepare_key_v1_matches_reference() {
    let input = |n: u8| -> Vec<u8> { (0..n).collect() };
    assert_eq!(
        prepare_key_v1(&input(8)).to_vec(),
        unhex("c4589a459956887caf0b408635c3c03b")
    );
    assert_eq!(
        prepare_key_v1(&input(10)).to_vec(),
        unhex("59930b1c55d783ac77df4c4ff261b0f1")
    );
    assert_eq!(
        prepare_key_v1(&input(64)).to_vec(),
        unhex("83bd84689f057f9ed9834b3ecb81d80e")
    );
}

/// 出所: SDK `utf8_to_a32forjs` の定義から手で導いた値。UTF-16 コード単位 `u` を `j` 番目に
/// `u << (24 - (j % 4) * 8)` で OR する（8bit に切り詰めない）。
/// - ASCII はそのまま。
/// - `abcé`（é = 0xE9 が j=3、shift 0）→ `61 62 63 E9`。
/// - `abc日`（日 = 0x65E5 が j=3、shift 0 なので 0x65 が j=2 の位置へ OR される）→
///   `61 62 (63|65) E5` = `61 62 67 E5`。
/// - `日`（0x65E5 が j=0、shift 24 で上位が溢れる）→ `E5`。
/// - 😀（U+1F600 = D83D DE00）→ j=0: 0x3D000000、j=1: 0xDE000000 を OR して先頭バイト 0xFF、次は 0x00。
#[test]
fn utf8_to_a32_for_js_keeps_the_sdk_quirks() {
    assert_eq!(utf8_to_a32_for_js("password"), b"password".to_vec());
    assert_eq!(utf8_to_a32_for_js(""), Vec::<u8>::new());
    assert_eq!(
        utf8_to_a32_for_js("abc\u{e9}"),
        vec![0x61, 0x62, 0x63, 0xE9]
    );
    assert_eq!(
        utf8_to_a32_for_js("abc\u{65e5}"),
        vec![0x61, 0x62, 0x67, 0xE5]
    );
    assert_eq!(utf8_to_a32_for_js("\u{65e5}"), vec![0xE5]);
    assert_eq!(utf8_to_a32_for_js("\u{1F600}"), vec![0xFF, 0x00]);
}

/// SDK の `stringhash` には既知値の公開テストが無い。手順（ゼロ埋めした 1 ブロックを 16384 回 ECB →
/// `[0..4] + [8..12]`）を、ECB の部品だけで別に組んだ期待値と照合する。
/// 加えて性質: 16 バイトを超えるメールは各ブロックの XOR で畳まれる（2 ブロックは XOR した 1 ブロックと同値）。
#[test]
fn stringhash64_follows_the_sdk_steps() {
    fn reference(key: &[u8; 16], mut block: [u8; 16]) -> [u8; 8] {
        for _ in 0..16384 {
            aes_ecb_encrypt(key, &mut block).unwrap();
        }
        let mut out = [0u8; 8];
        out[..4].copy_from_slice(&block[..4]);
        out[4..].copy_from_slice(&block[8..12]);
        out
    }
    let key = [9u8; 16];

    let mut block = [0u8; 16];
    block[..5].copy_from_slice(b"a@b.c");
    assert_eq!(stringhash64("a@b.c", &key), reference(&key, block));

    let a = "0123456789abcdef";
    let b = "ghijklmnopqrstuv";
    let xored: [u8; 16] = std::array::from_fn(|i| a.as_bytes()[i] ^ b.as_bytes()[i]);
    assert_eq!(
        stringhash64(&format!("{a}{b}"), &key),
        reference(&key, xored)
    );
}

// ---------------------------------------------------------------------------------------------
// RSA
// ---------------------------------------------------------------------------------------------

// 出所: Python（独立実装・標準ライブラリのみ。`random.seed(2536)` で 256bit の素数 p, q を作り、
// e = 65537, n = p*q, d = e^-1 mod (p-1)(q-1), u = pow(p, -1, q), c = pow(m, e, n)）。
const RSA_P: &str = "b4b7efb9194539d84ec39511f8cb9e5e62318424c2b95a10837889d0e0a819e9";
const RSA_Q: &str = "c85814d7c1c18798860af554424cc4aac13a44cf9814e4995c4c925e080b4bbd";
const RSA_D: &str = "989d39ad47f50149917dd9a9354b1e29956dbee9a42570783ad62ba5cc2ef674d4149a7b6b729e665bb09325be01a776ae8207d0a402eb6dfd4ec8d90eaf181";
const RSA_U: &str = "4b3936d3ed7f0830fee14da259d1aacc677c5d2fc22167964d65dd66b4780863";
/// CRT の `xp > xq` の枝になる (m, c)。
const RSA_M_XP_GT: &str = "f998e302f0e94c13337ee049616d17f6310307f93d56c72cf9089c00faeda34d7800ee650668f95bfc4c5afdfca554f1f173eec72c10971807362287ff6b8";
const RSA_C_XP_GT: &str = "57f703386b4a870aeeff731f5c3351cda1d83b03d5fe83d7194dcbb88ac21eb0a65974e7b5be889aa1ba2cf6ce0ec8f95e17fe9bd198368307098f5113d632ec";
/// CRT の `xp <= xq` の枝になる (m, c)。
const RSA_M_XP_LE: &str = "b5b3eb5a42ecb63dd73e44357cc9c0276a1992776f349186dcb4e18958777f4d5d18f1dba30585761eb259b6cd54ee0a86586a7a5b1d48973a1ae1914e598";
const RSA_C_XP_LE: &str = "53f7aae6bc79a64c442eccd9471752d606c416e89c9193180ebf0d7ea9d884415fe07afdf0fb607e9ff6441dc3c2f5cb3290fde366527f754517ceebbfd69050";

fn rsa_privk_blob() -> Vec<u8> {
    let mut blob = Vec::new();
    for v in [RSA_P, RSA_Q, RSA_D, RSA_U] {
        blob.extend(encode_mpi(&big(v)));
    }
    // 末尾は AES ブロックへのゼロ詰め（無視される）。
    blob.extend([0u8; 9]);
    blob
}

/// `u = p^-1 mod q` が SDK の定義（`decodeintarray` の `PRIV_P.InverseMod(PRIV_Q)` と
/// `rsadecrypt` の `((xq - xp) * u) % q`）と一致していること、MPI の読み出し、CRT の両方の枝。
#[test]
fn rsa_crt_decrypt_roundtrip() {
    let key = parse_rsa_private_key(&rsa_privk_blob()).unwrap();
    assert_eq!(key.p, big(RSA_P));
    assert_eq!(key.q, big(RSA_Q));
    assert_eq!(key.d, big(RSA_D));
    assert_eq!(key.u, big(RSA_U));
    // u * p ≡ 1 (mod q)
    assert_eq!((&key.u * &key.p) % &key.q, BigUint::from(1u8));

    for (m, c) in [(RSA_M_XP_GT, RSA_C_XP_GT), (RSA_M_XP_LE, RSA_C_XP_LE)] {
        let out = rsa_raw_decrypt_csid(&key, &encode_mpi(&big(c))).unwrap();
        // 幅は max(|p| + |q| - 2, 復号値の長さ) = 63（m は 500bit = 63 バイト）。
        assert_eq!(out.len(), 63);
        assert_eq!(BigUint::from_bytes_be(&out), big(m));
    }
}

/// 復号値が `|p| + |q| - 2` バイト（ここでは 62）より短いときは、左をゼロ埋めした固定幅になる
/// （SDK `decrypt` が先頭から `numbytes` を取るため）。RSA の 0 の復号は 0 なので、c = 0 なら
/// 全バイトがゼロの 62 バイトになる。
#[test]
fn rsa_decrypt_pads_to_fixed_width() {
    let key = parse_rsa_private_key(&rsa_privk_blob()).unwrap();
    let out = rsa_raw_decrypt_csid(&key, &encode_mpi(&BigUint::default())).unwrap();
    assert_eq!(out, vec![0u8; 62]);
}

#[test]
fn rsa_parse_rejects_bad_input_without_panicking() {
    let blob = rsa_privk_blob();
    // どこで切っても panic しない。
    for cut in 0..blob.len() {
        let _ = parse_rsa_private_key(&blob[..cut]);
    }
    assert!(parse_rsa_private_key(&[]).is_err());
    assert!(parse_rsa_private_key(&blob[..10]).is_err());
    // p = 0 は 0 除算になるので拒否する。
    let mut zero_p = encode_mpi(&BigUint::default());
    for v in [RSA_Q, RSA_D, RSA_U] {
        zero_p.extend(encode_mpi(&big(v)));
    }
    assert!(parse_rsa_private_key(&zero_p).is_err());
    // csid の MPI が切れている
    let key = parse_rsa_private_key(&blob).unwrap();
    assert!(rsa_raw_decrypt_csid(&key, &[0x01]).is_err());
    assert!(rsa_raw_decrypt_csid(&key, &[0x01, 0x00, 0xFF]).is_err());
}

#[test]
fn sid_takes_the_first_43_bytes() {
    let data: Vec<u8> = (0..62u8).collect();
    let sid = sid_from_csid(&data).unwrap();
    assert_eq!(sid.to_vec(), data[..43]);
    assert!(sid_from_csid(&data[..42]).is_err());
    assert!(sid_from_csid(&[]).is_err());
}

// ---------------------------------------------------------------------------------------------
// ファイル鍵
// ---------------------------------------------------------------------------------------------

/// 組み立て規則（`transferslot.cpp`: `key = transferkey; iv = ctriv; crc = macsmac;
/// xorblock(iv_bytes, key)`）を手で組んだ値で確かめる:
/// 先頭 16 バイト = `aes_key ^ (nonce || meta_mac)`、続く 16 バイト = `nonce || meta_mac`。
#[test]
fn file_key_pack_unpack_roundtrip() {
    let aes_key = [0x11u8; 16];
    let nonce = [1u8, 2, 3, 4, 5, 6, 7, 8];
    let meta_mac = [0x10u8, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17];

    let packed = pack_file_key(&aes_key, &nonce, &meta_mac);
    let mut expected = [0u8; 32];
    for i in 0..8 {
        expected[i] = 0x11 ^ nonce[i];
        expected[8 + i] = 0x11 ^ meta_mac[i];
        expected[16 + i] = nonce[i];
        expected[24 + i] = meta_mac[i];
    }
    assert_eq!(packed, expected);

    let key = unpack_file_key(&packed);
    assert_eq!(key.aes_key, aes_key);
    assert_eq!(key.nonce, nonce);
    assert_eq!(key.meta_mac, meta_mac);

    // 任意の 32 バイトでも往復する。
    let raw: [u8; 32] = std::array::from_fn(|i| (i * 13 + 5) as u8);
    let k = unpack_file_key(&raw);
    assert_eq!(pack_file_key(&k.aes_key, &k.nonce, &k.meta_mac), raw);
}

// ---------------------------------------------------------------------------------------------
// 属性
// ---------------------------------------------------------------------------------------------

#[test]
fn attributes_roundtrip() {
    let key = [3u8; 16];
    let attrs = serde_json::json!({"n": "日本語 name.txt", "c": "abc"});
    let ct = encrypt_attributes(&key, &attrs);
    assert_eq!(ct.len() % 16, 0);
    assert_eq!(decrypt_attributes(&key, &ct).unwrap(), attrs);

    // 平文が 16 の倍数ちょうど（`MEGA{"n":"abcd"}` = 16 バイト）ならパディングは増えない
    // （`makeattr` の `ll = (l + 6 + 15) & -16`）。
    let exact = serde_json::json!({"n": "abcd"});
    assert_eq!(encrypt_attributes(&key, &exact).len(), 16);
}

#[test]
fn attributes_reject_without_mega_prefix() {
    let key = [3u8; 16];
    // 鍵違い
    let ct = encrypt_attributes(&key, &serde_json::json!({"n": "x"}));
    assert!(decrypt_attributes(&[4u8; 16], &ct).is_err());
    // 接頭辞が `MEGA` でない平文を正しい鍵で暗号化したもの
    let mut bogus = b"NOPE{\"n\":\"x\"}".to_vec();
    bogus.resize(16, 0);
    aes_cbc_encrypt_zero_iv(&key, &mut bogus).unwrap();
    assert!(decrypt_attributes(&key, &bogus).is_err());
    // `MEGA` の後が `{` でない
    let mut bogus = b"MEGA[1]".to_vec();
    bogus.resize(16, 0);
    aes_cbc_encrypt_zero_iv(&key, &mut bogus).unwrap();
    assert!(decrypt_attributes(&key, &bogus).is_err());
    // 接頭辞はあるが JSON が壊れている
    let mut bogus = b"MEGA{\"n\":".to_vec();
    bogus.resize(16, 0);
    aes_cbc_encrypt_zero_iv(&key, &mut bogus).unwrap();
    assert!(decrypt_attributes(&key, &bogus).is_err());
}

/// 名前（`n`）が無い属性でも復号自体は成功する（`{}` を含む）。
#[test]
fn attributes_tolerate_missing_name() {
    let key = [3u8; 16];
    for attrs in [serde_json::json!({"c": "abc"}), serde_json::json!({})] {
        let ct = encrypt_attributes(&key, &attrs);
        let got = decrypt_attributes(&key, &ct).unwrap();
        assert_eq!(got, attrs);
        assert!(got.get("n").is_none());
    }
}

/// 長さが 16 の倍数でない・空・乱数的な暗号文は Err（panic しない）。
#[test]
fn attributes_reject_bad_lengths_without_panicking() {
    let key = [3u8; 16];
    assert!(decrypt_attributes(&key, &[]).is_err());
    for len in [1usize, 15, 17, 31, 33] {
        assert!(
            decrypt_attributes(&key, &vec![0xAB; len]).is_err(),
            "len={len}"
        );
    }
    assert!(decrypt_attributes(&key, &[0u8; 16]).is_err());
    assert!(decrypt_attributes(&key, &[0xFFu8; 32]).is_err());
}

// ---------------------------------------------------------------------------------------------
// MAC・チャンク境界
// ---------------------------------------------------------------------------------------------

/// `MacComparison_test.cpp` / `ChunkMacMap_test.cpp` には固定の MAC 値が無い（実ファイル内容から
/// 計算してノード鍵と比べる形・シリアライズ往復の形）。そこで SDK `macsmac` の手順
/// （`mac = 0` から、チャンク順に `mac = ECB(mac ^ chunk_mac)`、最後に語単位で
/// `m[0] ^= m[1]; m[1] = m[2] ^ m[3]`）を、ECB の部品だけを使って別に組んだものと照合する。
/// チャンク MAC 自体の既知値は `ctr_matches_sdk_regression_vectors`（SDK の MAC 出力）が担う。
#[test]
fn mac_condense_matches_the_sdk_steps() {
    let key = [5u8; 16];
    let macs: Vec<[u8; 16]> = (0..3u8)
        .map(|i| std::array::from_fn(|j| i.wrapping_mul(17).wrapping_add(j as u8)))
        .collect();

    let mut mac = [0u8; 16];
    for m in &macs {
        for (a, b) in mac.iter_mut().zip(m) {
            *a ^= b;
        }
        aes_ecb_encrypt(&key, &mut mac).unwrap();
    }
    let mut expected = [0u8; 8];
    for i in 0..4 {
        expected[i] = mac[i] ^ mac[4 + i];
        expected[4 + i] = mac[8 + i] ^ mac[12 + i];
    }
    assert_eq!(condense_macs(&macs, &key), expected);
    // チャンクが無ければ mac は 0 のまま
    assert_eq!(condense_macs(&[], &key), [0u8; 8]);
    // チャンクの順序に依存する（畳み込みは非可換）
    let mut swapped = macs.clone();
    swapped.swap(0, 2);
    assert_ne!(condense_macs(&swapped, &key), expected);
}

/// 性質: アップロード側（平文から MAC）とダウンロード側（暗号文を非整列な区間で復号して連結した
/// 平文から MAC）が、同じメタ MAC を作る。3 MiB 強（`ChunkMacMap_test.cpp` が使う境界サイズの近傍）。
#[test]
fn mac_is_the_same_for_upload_and_chunked_download() {
    let key = [0x21u8; 16];
    let nonce = [9, 8, 7, 6, 5, 4, 3, 2];
    let size = 3 * 1024 * 1024 + 12_345;
    let plain: Vec<u8> = (0..size as u64)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 7) as u8)
        .collect();

    let macs_of = |data: &[u8]| -> Vec<[u8; 16]> {
        chunk_boundaries(data.len() as u64)
            .into_iter()
            .map(|(s, l)| chunk_mac(&key, &nonce, &data[s as usize..(s + l) as usize]))
            .collect()
    };
    let upload = condense_macs(&macs_of(&plain), &key);

    let mut cipher = plain.clone();
    aes_ctr_apply(&key, &nonce, 0, &mut cipher);
    assert_ne!(cipher, plain);
    let mut decrypted = Vec::with_capacity(size);
    let mut pos = 0usize;
    while pos < size {
        let end = (pos + 100_003).min(size);
        let mut part = cipher[pos..end].to_vec();
        aes_ctr_apply(&key, &nonce, pos as u64, &mut part);
        decrypted.extend(part);
        pos = end;
    }
    assert_eq!(decrypted, plain);
    assert_eq!(condense_macs(&macs_of(&decrypted), &key), upload);

    // 1 バイト違えばメタ MAC も変わる
    let mut tampered = plain.clone();
    tampered[size / 2] ^= 1;
    assert_ne!(condense_macs(&macs_of(&tampered), &key), upload);
}

/// 出所: SDK `ChunkedHash::chunkfloor` / `chunkceil`（`utils.cpp`）。128 KiB から 128 KiB ずつ
/// 増える 8 個（合計 36 × 128 KiB = 4_718_592）、以降は 1 MiB（`8 * SEGSIZE`）。
#[test]
fn chunk_boundaries_follow_the_sdk_rule() {
    const K128: u64 = 131_072;
    assert!(chunk_boundaries(0).is_empty());
    assert_eq!(chunk_boundaries(1), vec![(0, 1)]);
    assert_eq!(chunk_boundaries(K128), vec![(0, K128)]);
    assert_eq!(chunk_boundaries(K128 + 1), vec![(0, K128), (K128, 1)]);
    assert_eq!(
        chunk_boundaries(3 * K128),
        vec![(0, K128), (K128, 2 * K128)]
    );

    // 28 × 128 KiB = 3_670_016（`ChunkMacMap_test.cpp` の境界サイズ）: 1〜7 倍の 7 個ちょうど。
    let b = chunk_boundaries(3_670_016);
    assert_eq!(b.len(), 7);
    assert_eq!(b[6], (21 * K128, 7 * K128));

    // 36 × 128 KiB = 4_718_592 が 8 個目の終端。その前後。
    let knee = 36 * K128;
    let b = chunk_boundaries(knee);
    assert_eq!(b.len(), 8);
    assert_eq!(b[7], (28 * K128, 8 * K128));
    let b = chunk_boundaries(knee + 1);
    assert_eq!(b.len(), 9);
    assert_eq!(b[8], (knee, 1));
    let b = chunk_boundaries(knee + 8 * K128);
    assert_eq!(b.len(), 9);
    assert_eq!(b[8], (knee, 8 * K128));

    // 10 MiB: 8 個 + 1 MiB × 5 + 端数 512 KiB
    let ten_mib = 10 * 1024 * 1024;
    let b = chunk_boundaries(ten_mib);
    assert_eq!(b.len(), 14);
    assert_eq!(b[12], (knee + 4 * 8 * K128, 8 * K128));
    assert_eq!(b[13], (knee + 5 * 8 * K128, 524_288));

    // 共通: 連続していて、合計が size に一致する。
    for size in [0u64, 1, K128, K128 + 1, 3_670_016, knee, knee + 1, ten_mib] {
        let b = chunk_boundaries(size);
        let mut next = 0;
        for (s, l) in &b {
            assert_eq!(*s, next);
            assert!(*l > 0);
            next = s + l;
        }
        assert_eq!(next, size);
    }
}

// ---------------------------------------------------------------------------------------------
// base64url
// ---------------------------------------------------------------------------------------------

/// 出所: RFC 4648（`hello` → `aGVsbG8=`、URL 安全表では `-_`、パディング無し）。
#[test]
fn base64url_roundtrip_and_leniency() {
    assert_eq!(b64_encode(b"hello"), "aGVsbG8");
    assert_eq!(b64_encode(&[0xFB, 0xFF, 0xBF]), "-_-_");
    assert_eq!(b64_decode("aGVsbG8").unwrap(), b"hello");
    // SDK の atob と同じく標準表・パディング付きも受ける。
    assert_eq!(b64_decode("aGVsbG8=").unwrap(), b"hello");
    assert_eq!(b64_decode("+/+/").unwrap(), vec![0xFB, 0xFF, 0xBF]);
    assert!(b64_decode("!!!").is_err());
}
