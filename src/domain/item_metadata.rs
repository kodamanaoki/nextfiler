//! Item metadata (EXIF date taken, image dimensions, audio tags, document page count; #1385).
//!
//! Reading the values is left to the OS property system (`item_metadata` in infrastructure).
//! This module holds only the container for the result that was read and the per-field comparison
//! rules. It does not touch the `windows` crate.

use std::cmp::Ordering;
use std::sync::Arc;
use std::time::SystemTime;

/// Metadata read from one item. A field without a value is `None` / empty.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ItemMetadata {
    /// Date taken (`System.Photo.DateTaken`; a point in time in UTC).
    pub date_taken: Option<SystemTime>,
    /// Image width (pixels).
    pub width: Option<u32>,
    /// Image height (pixels).
    pub height: Option<u32>,
    /// Title (`System.Title`).
    pub title: Option<String>,
    /// Artist (`System.Music.Artist`; can have multiple values).
    pub artists: Vec<String>,
    /// Album name (`System.Music.AlbumTitle`).
    pub album: Option<String>,
    /// Page count (`System.Document.PageCount`).
    pub page_count: Option<u32>,
}

impl ItemMetadata {
    /// Whether no field has a value.
    pub fn is_empty(&self) -> bool {
        *self == ItemMetadata::default()
    }
}

/// The metadata could not be read because another program has the file open for writing (#3384).
/// It says nothing about whether the file has metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileInUse;

/// One field that a metadata column represents. It corresponds one to one with a column.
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
    /// All fields (in the canonical column order).
    pub const ALL: [MetadataField; 6] = [
        MetadataField::DateTaken,
        MetadataField::Dimensions,
        MetadataField::Title,
        MetadataField::Artist,
        MetadataField::Album,
        MetadataField::PageCount,
    ];
}

/// Values preprocessed for comparison (#1385). For string fields it holds a lowercased string
/// (for the artist, joined with `"; "` and then lowercased), built **only once, when the value is
/// loaded**, so that nothing is allocated at every comparison (sorting runs on the UI thread, and
/// the number of comparisons is several times the number of items).
#[derive(Clone, Debug)]
pub struct MetadataSortValues {
    /// The original value (used to compare numeric and date-time fields, and for the display side
    /// to refer to).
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

/// Pixel count (width × height). Only when both are present.
fn pixels(m: &ItemMetadata) -> Option<(u64, u32)> {
    Some((u64::from(m.width?) * u64::from(m.height?), m.width?))
}

fn cmp_opt(a: &Option<String>, b: &Option<String>) -> Option<Ordering> {
    Some(a.as_ref()?.cmp(b.as_ref()?))
}

/// Compares `field` of two items. `Some` **only when both have a value**; `None` if either side
/// has no value (the caller decides whether a missing value goes first or last).
///
/// Image dimensions compare by pixel count, then by width for equal counts. Strings compare
/// lowercased. The artist compares by the lowercased string of the multiple values joined with
/// `"; "`. The lowercasing was already done when [`MetadataSortValues`] was built.
pub fn cmp_field(
    field: MetadataField,
    a: &MetadataSortValues,
    b: &MetadataSortValues,
) -> Option<Ordering> {
    cmp_field_values(field, a, b)
}

impl MetadataSortValues {
    /// Whether `field` has a value. **Whether a value exists is decided per field** — an MP3 that
    /// has only a title has "no value" for the date taken. If it were decided by whether the item
    /// has any metadata at all, MP3 and DOCX files would get mixed in among the photos when sorting
    /// by date taken (a defect observed in the running app).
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
    /// The lowercased string for comparison (title, artist, album). `None` for other fields.
    /// Used as the key for grouping (#2570).
    pub fn lowered_text(&self, field: MetadataField) -> Option<&str> {
        match field {
            MetadataField::Title => self.title.as_deref(),
            MetadataField::Artist => self.artist.as_deref(),
            MetadataField::Album => self.album.as_deref(),
            _ => None,
        }
    }

    /// The original spelling for a heading (not lowercased). The artist joins multiple values with
    /// `"; "`. Only the artist and album, whose value itself becomes the heading, are covered;
    /// others are `None` (a title makes its heading from the initial). Used for the headings of
    /// grouping (#2570).
    pub fn display_text(&self, field: MetadataField) -> Option<String> {
        match field {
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
        // Comparing by width alone gives 100x1 > 20x20, but by pixel count 100 < 400.
        assert_eq!(
            cmp(MetadataField::Dimensions, &dims(100, 1), &dims(20, 20)),
            Some(Ordering::Less)
        );
        // The same pixel count (12) goes by width.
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
        // A width alone or a height alone cannot be compared as an image size.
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
        // A string comparison would give "9" > "10", but it compares numerically.
        assert_eq!(
            cmp(MetadataField::PageCount, &early, &late),
            Some(Ordering::Less)
        );
    }
}
