/// Files up to this size use the simple PUT endpoint (Graph API limit: 4 MiB).
pub const SIMPLE_UPLOAD_LIMIT: usize = 4 * 1024 * 1024;
/// Each upload-session chunk must be a multiple of 320 KiB; 4 × 320 KiB ≈ 1.25 MiB gives
/// fine-grained progress updates without excessive HTTP round-trips.
pub const SESSION_CHUNK_SIZE: usize = 4 * 327_680; // 1.25 MiB = 4 × 320 KiB
/// Maximum number of retry attempts for a failed chunk upload.
pub const MAX_CHUNK_RETRIES: u32 = 3;
