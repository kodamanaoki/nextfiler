//! 画像ファイルそのものの回転（#2016）の型と純粋な規則。
//!
//! プレビュー内の回転（#1488）は表示だけを変える。こちらは実ファイルの画素を回して書き戻す。
//! 実装は `infrastructure::image_rotate`（WIC）で、ここには Win32 の型を持ち込まない。ジョブ
//! （`application`）は [`ImageRotator`] だけを知り、具体実装は `presentation` が注入する
//! （署名検証 `file_signature` と同じ形）。テストがスタブを差し込めるのもこの分離による。
//!
//! # JPEG は無劣化で回せるときだけ黙って回す
//!
//! WIC の JPEG エンコーダーは `BitmapTransform` を指定すると DCT 係数のまま回す（往復で画素が
//! 完全に一致する。#2016 で実測）。ただし**寸法が MCU の倍数でないと、何も言わずに再エンコード
//! へ落ちる**（往復で画素値が最大 73 ずれた）。どちらに落ちたかは結果から判別できないので、
//! 先に [`JpegLayout`] で判定し、無劣化で回せないものには触らずに [`RotateResult::NeedsReencode`]
//! を返す。再エンコードは利用者が確かめてから [`RotateMode::AllowReencode`] で頼む。
//!
//! 条件は jpegtran と同じで、右回転（時計回り）は**高さ**、左回転は**幅**が MCU の倍数で
//! あること（160×97 / 161×96 / 161×97 の往復で実測）。無劣化の回転の逆も無劣化なので、
//! 右へ回せたものは左へ回して元の画素へ戻る——Undo を逆回転で表せる根拠はここにある。
//!
//! # EXIF Orientation はそのまま残す
//!
//! 画素を回し、タグは書き換えない。タグを読むビューアーでの見え方は「タグの変換 ∘ 画素」で、
//! 回転どうしは可換なので、タグが回転（1/3/6/8）なら画素を回した向きのまま見える。タグが鏡像
//! （2/4/5/7）のときは鏡像と回転が反可換（`H ∘ R = R⁻¹ ∘ H`）なので、**逆向きに**回すと利用者の
//! 見ている絵が頼んだ向きに回る（[`QuarterTurn::under_orientation`]）。

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType};
use std::path::Path;

/// 四半回転の向き。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuarterTurn {
    /// 時計回り（右回転）。
    Clockwise,
    /// 反時計回り（左回転）。
    CounterClockwise,
}

impl QuarterTurn {
    /// 逆向き。Undo はこの向きで同じ項目を回す。
    pub fn inverse(self) -> Self {
        match self {
            Self::Clockwise => Self::CounterClockwise,
            Self::CounterClockwise => Self::Clockwise,
        }
    }

    /// EXIF Orientation の値 `orientation` を持つ画像で、見えている絵を `self` の向きへ回すために
    /// 画素を回す向き。鏡像のタグ（2/4/5/7）なら逆向き、それ以外（1/3/6/8・不正値・無し）はそのまま。
    pub fn under_orientation(self, orientation: Option<u16>) -> Self {
        match orientation {
            Some(2 | 4 | 5 | 7) => self.inverse(),
            _ => self,
        }
    }
}

/// 無劣化で回せない画像をどうするか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RotateMode {
    /// 無劣化で回せるものだけ回す。回せない JPEG には触らず [`RotateResult::NeedsReencode`]。
    LosslessOnly,
    /// 無劣化で回せない JPEG を再エンコードして回す（画質がわずかに落ちる）。
    AllowReencode,
}

/// 1 ファイルの回転の結果。失敗は `Err` で返す。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RotateResult {
    /// 回した。`reencoded` は JPEG を再エンコードしたか（`AllowReencode` でだけ真になる）。
    Rotated { reencoded: bool },
    /// 無劣化では回せない JPEG で、`LosslessOnly` だったので触らなかった。
    NeedsReencode,
    /// 回転を書き戻せない形式（GIF・TIFF・WebP・HEIC など）。触らなかった。
    Unsupported,
}

/// 画像ファイルを回して書き戻す依頼口。実装は `infrastructure::image_rotate::WicImageRotator`。
///
/// **ローカルの実ファイル限定**（WIC と `ReplaceFileW` が実ファイルパスを要求する）。判定は
/// 呼び出し側が場所で済ませてからジョブを投げる。失敗したときは元のファイルを 1 バイトも
/// 変えない（新しい中身を一時ファイルへ書き上げてから原子的に置き換える）。
pub trait ImageRotator: Send + Sync {
    fn rotate(
        &self,
        path: &Path,
        turn: QuarterTurn,
        mode: RotateMode,
    ) -> Result<RotateResult, AppError>;
}

/// 回転の対象にする拡張子（小文字）。WIC が標準で書き戻せる、単一フレームの形式に限る。
const SUPPORTED_EXTENSIONS: &[&str] = &["jpg", "jpeg", "jpe", "jfif", "png", "bmp"];

/// 名前の拡張子から、回転の対象になりうる画像か。中身が本当にその形式かはジョブが確かめる。
pub fn is_rotatable_image_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            SUPPORTED_EXTENSIONS
                .iter()
                .any(|s| s.eq_ignore_ascii_case(e))
        })
}

/// 回さずに断るリンクか。シンボリックリンクと、中身を透過的に読めない（不透明な）リパース
/// ポイントだけ（[`FileItem::is_opaque_reparse_point`]）。
///
/// 書き戻しの `ReplaceFileW` はリンクそのものを通常のファイルへ置き換えるので、リンクは回さない。
/// ただし重複除去（`0x80000013`）・WOF・Cloud Files のように担当フィルターが実体として見せる
/// タグは普通のファイルとして回す——リパース属性だけで断ると、重複除去ボリュームや SMB 共有の
/// JPEG が回せなくなる（PR#2741 レビュー P2）。コマンドの入口（選択の判定）と回転器（実行時の
/// 判定）が同じこの 1 つで決める。
pub fn is_unrotatable_link(item: &FileItem) -> bool {
    item.file_type == FileType::Symlink || item.is_opaque_reparse_point()
}

/// WIC が「フレーム」として見せない付随の画像を持つか。持つなら回さない（[`RotateResult::Unsupported`]）。
///
/// 書き戻しはエンコーダーが一から組み立てるストリームなので、WIC のフレーム数（1）に現れない
/// データは失われる（セルフレビュー H1）:
///
/// - **JPEG の MPF**（APP2 の `MPF\0`）。Ultra HDR のゲインマップ・MPO の別視点が EOI の後ろに
///   連結されていて、MPF がその位置を指す。回すと付随の画像が消え、Undo でも戻らない。
/// - **APNG**（IDAT より前の `acTL`）。WIC の PNG デコーダーはアニメーションのフレームを列挙しない。
pub fn carries_extra_images(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return jpeg_has_mpf(bytes);
    }
    const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if bytes.starts_with(PNG_SIGNATURE) {
        return png_is_animated(&bytes[PNG_SIGNATURE.len()..]);
    }
    false
}

/// SOS より前に `MPF\0` で始まる APP2 があるか。
fn jpeg_has_mpf(bytes: &[u8]) -> bool {
    let mut i = 2;
    loop {
        let Some(&b) = bytes.get(i) else {
            return false;
        };
        if b != 0xFF {
            i += 1;
            continue;
        }
        while bytes.get(i) == Some(&0xFF) {
            i += 1;
        }
        let Some(&marker) = bytes.get(i) else {
            return false;
        };
        i += 1;
        match marker {
            0xD0..=0xD7 | 0x01 => continue,
            0xD9 | 0xDA => return false,
            _ => {}
        }
        let (Some(&hi), Some(&lo)) = (bytes.get(i), bytes.get(i + 1)) else {
            return false;
        };
        let len = u16::from_be_bytes([hi, lo]) as usize;
        if len < 2 {
            return false;
        }
        if marker == 0xE2 && bytes.get(i + 2..i + 6) == Some(b"MPF\0".as_slice()) {
            return true;
        }
        i += len;
    }
}

/// IDAT より前に `acTL` があるか（シグネチャの後ろのチャンク列を渡す）。
fn png_is_animated(chunks: &[u8]) -> bool {
    let mut i = 0;
    while let Some(header) = chunks.get(i..i + 8) {
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        match &header[4..8] {
            b"acTL" => return true,
            b"IDAT" | b"IEND" => return false,
            _ => {}
        }
        i = match i.checked_add(12).and_then(|n| n.checked_add(len)) {
            Some(n) => n,
            None => return false,
        };
    }
    false
}

/// JPEG のフレームヘッダー（SOF）から読んだ寸法と MCU。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JpegLayout {
    pub width: u32,
    pub height: u32,
    /// MCU の幅（画素）。成分の水平サンプリング係数の最大 × 8。
    pub mcu_width: u32,
    /// MCU の高さ（画素）。成分の垂直サンプリング係数の最大 × 8。
    pub mcu_height: u32,
}

impl JpegLayout {
    /// `turn` の向きへ無劣化で回せるか。右回転は高さ、左回転は幅が MCU の倍数であること。
    pub fn lossless(&self, turn: QuarterTurn) -> bool {
        match turn {
            QuarterTurn::Clockwise => self.height.is_multiple_of(self.mcu_height),
            QuarterTurn::CounterClockwise => self.width.is_multiple_of(self.mcu_width),
        }
    }
}

/// JPEG のバイト列から最初のフレームヘッダーを読む。JPEG でない・壊れている・寸法が 0
/// （DNL で後から決まる形）なら `None`。
pub fn parse_jpeg_layout(bytes: &[u8]) -> Option<JpegLayout> {
    if bytes.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2;
    loop {
        // マーカーの前の詰め物（0xFF の連続）を飛ばす。
        while *bytes.get(i)? != 0xFF {
            i += 1;
        }
        while *bytes.get(i)? == 0xFF {
            i += 1;
        }
        let marker = *bytes.get(i)?;
        i += 1;
        match marker {
            // 長さを持たない単独マーカー（RSTn・TEM）。
            0xD0..=0xD7 | 0x01 => continue,
            // 画像の終わり・スキャンの始まりまでにフレームヘッダーが無い。
            0xD9 | 0xDA => return None,
            _ => {}
        }
        let len = u16::from_be_bytes([*bytes.get(i)?, *bytes.get(i + 1)?]) as usize;
        if len < 2 {
            return None;
        }
        let body = bytes.get(i + 2..i + len)?;
        // SOF0〜SOF15。ただし DHT（C4）・JPG（C8）・DAC（CC）は同じ帯にある別物。
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            return frame_layout(body);
        }
        i += len;
    }
}

/// SOF の本体（精度・高さ・幅・成分数・成分ごとの [id, 係数, 量子化表]）から寸法と MCU を出す。
fn frame_layout(body: &[u8]) -> Option<JpegLayout> {
    let height = u16::from_be_bytes([*body.get(1)?, *body.get(2)?]) as u32;
    let width = u16::from_be_bytes([*body.get(3)?, *body.get(4)?]) as u32;
    let components = *body.get(5)? as usize;
    if width == 0 || height == 0 || components == 0 {
        return None;
    }
    let (mut h_max, mut v_max) = (1u32, 1u32);
    for c in 0..components {
        let factors = *body.get(6 + c * 3 + 1)?;
        let (h, v) = ((factors >> 4) as u32, (factors & 0x0F) as u32);
        if h == 0 || v == 0 {
            return None;
        }
        h_max = h_max.max(h);
        v_max = v_max.max(v);
    }
    // 成分が 1 つのときは係数に関係なく 8×8 のブロック単位（非インターリーブ）。
    if components == 1 {
        (h_max, v_max) = (1, 1);
    }
    Some(JpegLayout {
        width,
        height,
        mcu_width: h_max * 8,
        mcu_height: v_max * 8,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SOI + APP0（ダミー）+ SOF0 + SOS の最小の並び。
    fn jpeg_with_sof(marker: u8, w: u16, h: u16, comps: &[u8]) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB];
        let len = 2 + 6 + comps.len() * 3;
        v.extend([0xFF, marker, (len >> 8) as u8, len as u8, 8]);
        v.extend(h.to_be_bytes());
        v.extend(w.to_be_bytes());
        v.push(comps.len() as u8);
        for (i, f) in comps.iter().enumerate() {
            v.extend([i as u8 + 1, *f, 0]);
        }
        v.extend([0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);
        v
    }

    #[test]
    fn mcu_follows_the_largest_sampling_factors() {
        let l = parse_jpeg_layout(&jpeg_with_sof(0xC0, 4000, 3000, &[0x22, 0x11, 0x11])).unwrap();
        assert_eq!(
            (l.width, l.height, l.mcu_width, l.mcu_height),
            (4000, 3000, 16, 16)
        );
        let l = parse_jpeg_layout(&jpeg_with_sof(0xC0, 100, 50, &[0x21, 0x11, 0x11])).unwrap();
        assert_eq!((l.mcu_width, l.mcu_height), (16, 8), "4:2:2");
        let l = parse_jpeg_layout(&jpeg_with_sof(0xC2, 100, 50, &[0x11, 0x11, 0x11])).unwrap();
        assert_eq!(
            (l.mcu_width, l.mcu_height),
            (8, 8),
            "4:4:4・プログレッシブの SOF2"
        );
        let l = parse_jpeg_layout(&jpeg_with_sof(0xC0, 100, 50, &[0x22])).unwrap();
        assert_eq!(
            (l.mcu_width, l.mcu_height),
            (8, 8),
            "グレースケールは係数に関係なく 8"
        );
    }

    /// DHT（C4）は SOF の帯にあるがフレームヘッダーではない。読み飛ばして本物の SOF を拾う。
    #[test]
    fn dht_in_the_sof_band_is_skipped() {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xC4, 0x00, 0x03, 0x00];
        v.extend(&jpeg_with_sof(0xC0, 32, 16, &[0x22, 0x11, 0x11])[2..]);
        let l = parse_jpeg_layout(&v).unwrap();
        assert_eq!((l.width, l.height), (32, 16));
    }

    #[test]
    fn non_jpeg_or_truncated_is_none() {
        assert_eq!(parse_jpeg_layout(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(parse_jpeg_layout(&[0xFF, 0xD8, 0xFF]), None);
        let v = jpeg_with_sof(0xC0, 0, 16, &[0x11]);
        assert_eq!(parse_jpeg_layout(&v), None, "高さ 0（DNL）は判定しない");
    }

    /// 右回転は高さ、左回転は幅だけを見る（160×97 / 161×96 の往復で実測した規則）。
    #[test]
    fn lossless_depends_on_the_turn() {
        let l = |w, h| JpegLayout {
            width: w,
            height: h,
            mcu_width: 16,
            mcu_height: 16,
        };
        assert!(l(161, 96).lossless(QuarterTurn::Clockwise));
        assert!(!l(161, 96).lossless(QuarterTurn::CounterClockwise));
        assert!(!l(160, 97).lossless(QuarterTurn::Clockwise));
        assert!(l(160, 97).lossless(QuarterTurn::CounterClockwise));
        assert!(!l(4000, 3000).lossless(QuarterTurn::Clockwise));
    }

    #[test]
    fn mirrored_orientation_inverts_the_turn() {
        for o in [None, Some(1), Some(3), Some(6), Some(8), Some(0), Some(9)] {
            assert_eq!(
                QuarterTurn::Clockwise.under_orientation(o),
                QuarterTurn::Clockwise,
                "{o:?}"
            );
        }
        for o in [2, 4, 5, 7] {
            assert_eq!(
                QuarterTurn::Clockwise.under_orientation(Some(o)),
                QuarterTurn::CounterClockwise,
                "{o}"
            );
        }
    }

    /// 落ちる条件: MPF を持つ JPEG・APNG を回してしまう（付随の画像が消える）／MPF でない
    /// APP2（ICC プロファイル）や普通の PNG まで断る。
    #[test]
    fn extra_images_are_detected_for_mpf_jpeg_and_apng() {
        let app2 = |payload: &[u8]| {
            let mut v = vec![0xFF, 0xE2];
            v.extend(((payload.len() + 2) as u16).to_be_bytes());
            v.extend(payload);
            v
        };
        let base = jpeg_with_sof(0xC0, 32, 16, &[0x22, 0x11, 0x11]);
        let with = |seg: Vec<u8>| {
            let mut v = base[..2].to_vec();
            v.extend(seg);
            v.extend(&base[2..]);
            v
        };
        assert!(carries_extra_images(&with(app2(b"MPF\0II*\0"))));
        assert!(!carries_extra_images(&with(app2(b"ICC_PROFILE\0"))));
        assert!(!carries_extra_images(&base));

        let chunk = |kind: &[u8], data: &[u8]| {
            let mut v = (data.len() as u32).to_be_bytes().to_vec();
            v.extend(kind);
            v.extend(data);
            v.extend([0, 0, 0, 0]);
            v
        };
        let png = |chunks: Vec<Vec<u8>>| {
            let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
            for c in chunks {
                v.extend(c);
            }
            v
        };
        let ihdr = chunk(b"IHDR", &[0; 13]);
        assert!(carries_extra_images(&png(vec![
            ihdr.clone(),
            chunk(b"acTL", &[0; 8]),
            chunk(b"IDAT", &[0; 4]),
        ])));
        assert!(!carries_extra_images(&png(vec![
            ihdr.clone(),
            chunk(b"IDAT", &[0; 4]),
            chunk(b"IEND", &[]),
        ])));
        assert!(!carries_extra_images(b"BM not checked"));
    }

    /// 落ちる条件: 透過的なタグ（重複除去・Cloud Files）までリンクとして断る／シンボリック
    /// リンク・名前代理・タグ不明のリパースを通す。
    #[test]
    fn only_symlinks_and_opaque_reparse_points_are_unrotatable() {
        const REPARSE: u32 = 0x400;
        let item = |kind: FileType, attrs: u32, tag: u32| {
            FileItem::new("a.jpg".into(), "a.jpg".into(), kind, 0, None, attrs)
                .with_reparse_tag(tag)
        };
        assert!(!is_unrotatable_link(&item(FileType::File, 0x20, 0)));
        assert!(!is_unrotatable_link(&item(
            FileType::File,
            REPARSE,
            0x8000_0013
        )));
        assert!(!is_unrotatable_link(&item(
            FileType::File,
            REPARSE,
            0x9000_601A
        )));
        assert!(is_unrotatable_link(&item(
            FileType::Symlink,
            REPARSE,
            0xA000_000C
        )));
        assert!(is_unrotatable_link(&item(
            FileType::File,
            REPARSE,
            0xA000_0003
        )));
        assert!(is_unrotatable_link(&item(FileType::File, REPARSE, 0)));
    }

    #[test]
    fn rotatable_names_are_jpeg_png_bmp() {
        for n in ["a.JPG", "b.jpeg", "c.jfif", "d.png", "e.Bmp", "f.jpe"] {
            assert!(is_rotatable_image_name(n), "{n}");
        }
        for n in ["a.gif", "b.tiff", "c.webp", "d.heic", "noext", "x.jpg.txt"] {
            assert!(!is_rotatable_image_name(n), "{n}");
        }
    }
}
