//! 項目メタデータ（EXIF 撮影日時・画像サイズ・音声タグ・文書のページ数, #1385）。
//!
//! 値の読み取りは OS のプロパティシステムに任せる（infrastructure の `item_metadata`）。
//! ここは読んだ結果の入れ物と、フィールドごとの比較規則だけを持つ。`windows` クレートには
//! 触れない。

use std::cmp::Ordering;
use std::sync::Arc;
use std::time::SystemTime;

/// 1 項目から読めたメタデータ。値が無いフィールドは `None` / 空。
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ItemMetadata {
    /// 撮影日時（`System.Photo.DateTaken`。UTC の時刻点）。
    pub date_taken: Option<SystemTime>,
    /// 画像の幅（画素）。
    pub width: Option<u32>,
    /// 画像の高さ（画素）。
    pub height: Option<u32>,
    /// タイトル（`System.Title`）。
    pub title: Option<String>,
    /// アーティスト（`System.Music.Artist`。複数値を持ちうる）。
    pub artists: Vec<String>,
    /// アルバム名（`System.Music.AlbumTitle`）。
    pub album: Option<String>,
    /// ページ数（`System.Document.PageCount`）。
    pub page_count: Option<u32>,
}

impl ItemMetadata {
    /// どのフィールドにも値が無いか。
    pub fn is_empty(&self) -> bool {
        *self == ItemMetadata::default()
    }
}

/// メタデータ列が表す 1 フィールド。列と 1 対 1 に対応する。
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum MetadataField {
    DateTaken,
    Dimensions,
    Title,
    Artist,
    Album,
    PageCount,
}

impl MetadataField {
    /// 全フィールド（列の正準順）。
    pub const ALL: [MetadataField; 6] = [
        MetadataField::DateTaken,
        MetadataField::Dimensions,
        MetadataField::Title,
        MetadataField::Artist,
        MetadataField::Album,
        MetadataField::PageCount,
    ];
}

/// 比較用に前処理した値（#1385）。文字列フィールドは小文字化（アーティストは `"; "` で連ねてから
/// 小文字化）した文字列を**値を載せる時点で 1 回だけ**作って持つ。比較のたびに確保しないため
/// （並べ替えは UI スレッドで走り、比較回数は項目数の数倍になる）。
#[derive(Clone, Debug)]
pub struct MetadataSortValues {
    /// 元の値（数値・日時フィールドの比較と、表示側の参照に使う）。
    pub meta: Arc<ItemMetadata>,
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
}

impl From<Arc<ItemMetadata>> for MetadataSortValues {
    fn from(meta: Arc<ItemMetadata>) -> Self {
        let artist = if meta.artists.is_empty() {
            None
        } else {
            Some(meta.artists.join("; ").to_lowercase())
        };
        Self {
            title: meta.title.as_ref().map(|t| t.to_lowercase()),
            album: meta.album.as_ref().map(|t| t.to_lowercase()),
            artist,
            meta,
        }
    }
}

/// 画素数（幅 × 高さ）。両方あるときだけ。
fn pixels(m: &ItemMetadata) -> Option<(u64, u32)> {
    Some((u64::from(m.width?) * u64::from(m.height?), m.width?))
}

fn cmp_opt(a: &Option<String>, b: &Option<String>) -> Option<Ordering> {
    Some(a.as_ref()?.cmp(b.as_ref()?))
}

/// 2 項目の `field` を比べる。**両方に値があるときだけ** `Some`。片側でも値が無ければ `None`
/// （値なしを先頭・末尾のどちらへ置くかは呼び出し側が決める）。
///
/// 画像サイズは画素数、同数なら幅の順。文字列は小文字化して比べる。アーティストは複数値を
/// `"; "` で連ねた文字列の小文字化で比べる。小文字化は [`MetadataSortValues`] の構築時に済んでいる。
pub fn cmp_field(
    field: MetadataField,
    a: &MetadataSortValues,
    b: &MetadataSortValues,
) -> Option<Ordering> {
    cmp_field_values(field, a, b)
}

impl MetadataSortValues {
    /// `field` に値があるか。**値の有無はフィールド単位**で決まる——タイトルだけを持つ MP3 は
    /// 撮影日時では「値なし」。項目が何かしらのメタデータを持つかで判定すると、撮影日時で
    /// 並べたときに MP3 や DOCX が写真の間へ混ざる（実機で観測した欠陥）。
    pub fn has(&self, field: MetadataField) -> bool {
        match field {
            MetadataField::DateTaken => self.meta.date_taken.is_some(),
            MetadataField::Dimensions => pixels(&self.meta).is_some(),
            MetadataField::Title => self.title.is_some(),
            MetadataField::Artist => self.artist.is_some(),
            MetadataField::Album => self.album.is_some(),
            MetadataField::PageCount => self.meta.page_count.is_some(),
        }
    }
}

impl MetadataSortValues {
    /// 小文字化済みの比較用文字列（タイトル・アーティスト・アルバム）。他のフィールドは `None`。
    /// グループ化（#2570）のキーに使う。
    pub fn lowered_text(&self, field: MetadataField) -> Option<&str> {
        match field {
            MetadataField::Title => self.title.as_deref(),
            MetadataField::Artist => self.artist.as_deref(),
            MetadataField::Album => self.album.as_deref(),
            _ => None,
        }
    }

    /// 見出し用の元表記（小文字化していない）。アーティストは複数値を `"; "` で連ねる。
    /// 値が無ければ `None`。グループ化（#2570）の見出しに使う。
    pub fn display_text(&self, field: MetadataField) -> Option<String> {
        match field {
            MetadataField::Title => self.meta.title.clone(),
            MetadataField::Artist => {
                (!self.meta.artists.is_empty()).then(|| self.meta.artists.join("; "))
            }
            MetadataField::Album => self.meta.album.clone(),
            _ => None,
        }
    }
}

fn cmp_field_values(
    field: MetadataField,
    a: &MetadataSortValues,
    b: &MetadataSortValues,
) -> Option<Ordering> {
    match field {
        MetadataField::DateTaken => Some(a.meta.date_taken?.cmp(&b.meta.date_taken?)),
        MetadataField::Dimensions => Some(pixels(&a.meta)?.cmp(&pixels(&b.meta)?)),
        MetadataField::Title => cmp_opt(&a.title, &b.title),
        MetadataField::Artist => cmp_opt(&a.artist, &b.artist),
        MetadataField::Album => cmp_opt(&a.album, &b.album),
        MetadataField::PageCount => Some(a.meta.page_count?.cmp(&b.meta.page_count?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn cmp(field: MetadataField, a: &ItemMetadata, b: &ItemMetadata) -> Option<Ordering> {
        cmp_field(
            field,
            &MetadataSortValues::from(Arc::new(a.clone())),
            &MetadataSortValues::from(Arc::new(b.clone())),
        )
    }

    fn dims(w: u32, h: u32) -> ItemMetadata {
        ItemMetadata {
            width: Some(w),
            height: Some(h),
            ..Default::default()
        }
    }

    #[test]
    fn is_empty_only_when_no_field_has_a_value() {
        assert!(ItemMetadata::default().is_empty());
        assert!(
            !ItemMetadata {
                page_count: Some(1),
                ..Default::default()
            }
            .is_empty()
        );
    }

    #[test]
    fn dimensions_compare_by_pixel_count_then_width() {
        // 幅だけで比べると 100x1 > 20x20 になるが、画素数では 100 < 400。
        assert_eq!(
            cmp(MetadataField::Dimensions, &dims(100, 1), &dims(20, 20)),
            Some(Ordering::Less)
        );
        // 同じ画素数（12）は幅の順。
        assert_eq!(
            cmp(MetadataField::Dimensions, &dims(3, 4), &dims(4, 3)),
            Some(Ordering::Less)
        );
        assert_eq!(
            cmp(MetadataField::Dimensions, &dims(3, 4), &dims(3, 4)),
            Some(Ordering::Equal)
        );
    }

    #[test]
    fn missing_on_either_side_gives_none() {
        let empty = ItemMetadata::default();
        for field in MetadataField::ALL {
            let full = ItemMetadata {
                date_taken: Some(SystemTime::UNIX_EPOCH),
                width: Some(1),
                height: Some(1),
                title: Some("t".into()),
                artists: vec!["a".into()],
                album: Some("al".into()),
                page_count: Some(1),
            };
            assert_eq!(cmp(field, &full, &empty), None, "{field:?}");
            assert_eq!(cmp(field, &empty, &full), None, "{field:?}");
            assert_eq!(cmp(field, &empty, &empty), None, "{field:?}");
        }
        // 幅だけ・高さだけでは画像サイズとして比べられない。
        let width_only = ItemMetadata {
            width: Some(5),
            ..Default::default()
        };
        assert_eq!(
            cmp(MetadataField::Dimensions, &width_only, &dims(1, 1)),
            None
        );
    }

    #[test]
    fn text_fields_compare_case_insensitively() {
        let a = ItemMetadata {
            title: Some("Apple".into()),
            album: Some("zeta".into()),
            artists: vec!["Bob".into(), "Carol".into()],
            ..Default::default()
        };
        let b = ItemMetadata {
            title: Some("apple".into()),
            album: Some("Alpha".into()),
            artists: vec!["bob".into(), "dave".into()],
            ..Default::default()
        };
        assert_eq!(cmp(MetadataField::Title, &a, &b), Some(Ordering::Equal));
        assert_eq!(cmp(MetadataField::Album, &a, &b), Some(Ordering::Greater));
        assert_eq!(cmp(MetadataField::Artist, &a, &b), Some(Ordering::Less));
    }

    #[test]
    fn date_and_page_count_compare_numerically() {
        let early = ItemMetadata {
            date_taken: Some(SystemTime::UNIX_EPOCH),
            page_count: Some(9),
            ..Default::default()
        };
        let late = ItemMetadata {
            date_taken: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1)),
            page_count: Some(10),
            ..Default::default()
        };
        assert_eq!(
            cmp(MetadataField::DateTaken, &early, &late),
            Some(Ordering::Less)
        );
        // 文字列比較なら "9" > "10" になるが、数値で比べる。
        assert_eq!(
            cmp(MetadataField::PageCount, &early, &late),
            Some(Ordering::Less)
        );
    }
}
