//! ファイル内容のハッシュ計算と、期待値との突き合わせ（#643）。
//!
//! 読み取りストリーム（[`std::io::Read`]）だけを相手にし、どの `FileSystem` から来た
//! ストリームかは問わない。`FileSystem::open_read` はローカル・アーカイブ内・クラウド・
//! 接続型（SFTP/FTP/WebDAV）のすべてが実装しているため、これだけで全 FS のファイルを
//! 検証できる（Issue 本文の「ローカル限定」から広げた判断。ストリーミングで読むだけなので
//! FS ごとの追加コストが無い）。
//!
//! **複数アルゴリズムは 1 パスで同時に計算する。** 3 回読み直すと、ネットワーク越しの FS では
//! 転送量が 3 倍になる（ローカルでも I/O が 3 倍）。読み出したチャンクを各ダイジェストへ
//! 配るだけなので、追加コストは CPU 時間だけで済む。
//!
//! **重複ファイル検索（#879）との共有を前提にした形にしてある。** [`hash_stream`] の `limit` は
//! 「先頭 N バイトだけ読んで打ち切る」指定で、#879 の段階比較（サイズ一致 → 先頭ブロックの
//! ハッシュ → 全体のハッシュ）の前半をこの関数のまま使える。打ち切ったかどうかは
//! [`HashOutcome::truncated`] が持つので、「先頭一致」と「全体一致」を呼び出し側が取り違え
//! ない。`limit` を実際の転送量に効かせたい FS（アーカイブは `open_read` が実体を丸ごと
//! 展開してから返す）向けには [`FileSystem::open_read_bounded`] があるので、ストリームを
//! 開く側でそちらを選ぶ。
//!
//! [`FileSystem::open_read_bounded`]: crate::domain::file_system::FileSystem::open_read_bounded

use crate::domain::error::AppError;
use md5::Context as Md5Context;
use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

/// 1 回の `read` で読み出すバイト数。
///
/// 転送コピー（`job_manager.rs` のストリーミング経路）は 8 KiB だが、こちらは書き込み先が
/// 無く「読んでダイジェストへ配る」だけなので、チャンクを大きく取るほど 1 バイトあたりの
/// 呼び出し回数が減る。64 KiB はキャンセルの応答性（1 チャンクの処理が終わるまで止まれない）
/// と読み出し効率の折り合いで、ネットワーク FS でも 1 チャンクが数十 ms を超えない範囲。
const CHUNK_SIZE: usize = 64 * 1024;

/// 計算できるハッシュアルゴリズム。
///
/// 並び順が**そのまま表示順**になる。SHA-256 を先頭に置くのは、配布物の改ざん検証という
/// 主用途で意味を持つのがこれだけだから（MD5 と SHA-1 は衝突を意図的に作れることが実証済みで、
/// 改ざん検証には使えない）。それでも 2 つを残すのは、配布元が MD5 / SHA-1 しか公開して
/// いない場合に照合できないと困るため。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HashAlgorithm {
    Sha256,
    Sha1,
    Md5,
    /// SFV（#1391）専用。`ALL` と [`HashAlgorithm::from_hex_len`] には含めない。
    Crc32,
}

impl HashAlgorithm {
    /// 表示・計算の既定順（宣言順）。
    pub const ALL: [HashAlgorithm; 3] = [Self::Sha256, Self::Sha1, Self::Md5];

    /// UI に出す名前。配布元の公開表記に合わせた綴りで、翻訳しない（`SHA-256` は固有名詞で
    /// あり、期待値の貼り付け元と突き合わせるときに同じ字面である方が迷わない）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Sha256 => "SHA-256",
            Self::Sha1 => "SHA-1",
            Self::Md5 => "MD5",
            Self::Crc32 => "CRC32",
        }
    }

    /// 16 進表記にしたときの桁数。
    pub fn hex_len(self) -> usize {
        match self {
            Self::Sha256 => 64,
            Self::Sha1 => 40,
            Self::Md5 => 32,
            Self::Crc32 => 8,
        }
    }

    /// 16 進表記の桁数からアルゴリズムを引く。
    ///
    /// 期待ハッシュの貼り付け欄で「どのアルゴリズムの値を貼られたか」を決めるのに使う。
    /// 3 種の桁数（64 / 40 / 32）は互いに異なるので一意に定まり、ユーザーにアルゴリズムを
    /// 選ばせる必要がない。
    ///
    /// **[`Self::Crc32`]（8 桁）は意図的に除外している。** `ALL` から探すので入らないが、
    /// 入れると貼り付け値の判定が 8 桁の 16 進を期待値と誤認し、名前中の 8 桁 16 進
    /// （`deadbeef` など）まで拾ってしまう。CRC32 は SFV として行ごとに読む経路だけが扱う。
    pub fn from_hex_len(len: usize) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.hex_len() == len)
    }
}

/// 1 アルゴリズム分の計算結果。`hex` は小文字 16 進。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HashOutput {
    pub algorithm: HashAlgorithm,
    pub hex: String,
}

/// [`hash_stream`] の結果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HashOutcome {
    /// 要求したアルゴリズムと同じ順の計算結果。
    pub hashes: Vec<HashOutput>,
    /// 実際にダイジェストへ流したバイト数。
    pub bytes_hashed: u64,
    /// `limit` に達して打ち切ったか（#879 の段階比較で「先頭一致」と「全体一致」を
    /// 取り違えないための印）。`limit` 未指定なら常に false。
    pub truncated: bool,
}

impl HashOutcome {
    /// 指定アルゴリズムの 16 進値を引く。
    pub fn get(&self, algorithm: HashAlgorithm) -> Option<&str> {
        self.hashes
            .iter()
            .find(|h| h.algorithm == algorithm)
            .map(|h| h.hex.as_str())
    }
}

/// 複数アルゴリズムを 1 パスで回すための束。要求されたものだけを持つ。
#[derive(Default)]
struct MultiHasher {
    sha256: Option<Sha256>,
    sha1: Option<Sha1>,
    md5: Option<Md5Context>,
    crc32: Option<crc32fast::Hasher>,
}

impl MultiHasher {
    fn new(algorithms: &[HashAlgorithm]) -> Self {
        let mut h = Self::default();
        for a in algorithms {
            match a {
                HashAlgorithm::Sha256 => h.sha256 = Some(Sha256::new()),
                HashAlgorithm::Sha1 => h.sha1 = Some(Sha1::new()),
                HashAlgorithm::Md5 => h.md5 = Some(Md5Context::new()),
                HashAlgorithm::Crc32 => h.crc32 = Some(crc32fast::Hasher::new()),
            }
        }
        h
    }

    fn update(&mut self, bytes: &[u8]) {
        if let Some(s) = self.sha256.as_mut() {
            s.update(bytes);
        }
        if let Some(s) = self.sha1.as_mut() {
            s.update(bytes);
        }
        if let Some(m) = self.md5.as_mut() {
            m.consume(bytes);
        }
        if let Some(c) = self.crc32.as_mut() {
            c.update(bytes);
        }
    }

    /// 要求順のまま結果を取り出す。同じアルゴリズムを 2 回要求されても計算は 1 回で、
    /// 結果だけを複製する（重複要求は UI の都合で起こりうる）。
    fn finish(self, algorithms: &[HashAlgorithm]) -> Vec<HashOutput> {
        let sha256 = self.sha256.map(|s| hex_lower(&s.finalize()));
        let sha1 = self.sha1.map(|s| hex_lower(&s.finalize()));
        let md5 = self.md5.map(|m| hex_lower(&m.finalize().0));
        let crc32 = self.crc32.map(|c| format!("{:08x}", c.finalize()));
        algorithms
            .iter()
            .filter_map(|a| {
                let hex = match a {
                    HashAlgorithm::Sha256 => sha256.clone(),
                    HashAlgorithm::Sha1 => sha1.clone(),
                    HashAlgorithm::Md5 => md5.clone(),
                    HashAlgorithm::Crc32 => crc32.clone(),
                }?;
                Some(HashOutput { algorithm: *a, hex })
            })
            .collect()
    }
}

/// バイト列を小文字 16 進へ。
fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        // `String` への `write!` は失敗しないので握り潰してよい。
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// ストリームを最後まで（`limit` 指定時は先頭 `limit` バイトまで）読み、要求された
/// アルゴリズムのハッシュを 1 パスで計算する。
///
/// - `cancel` が立ったら [`AppError::OperationCancelled`] で抜ける。判定はチャンク境界
///   ごとなので、応答の粒度は [`CHUNK_SIZE`] 1 つ分。
/// - `progress` には「ここまでに読んだ累計バイト数」を渡す。総量は呼び出し側が知っている
///   （`FileItem::size`）ので、ここでは分子だけを報告して割合の計算は任せる。
/// - `limit` が 0 のときは 1 バイトも読まず、空入力のハッシュを返す（ストリームを開いた
///   側が `open_read_bounded(_, 0)` を渡した場合の素直な帰結）。
pub fn hash_stream(
    reader: &mut dyn Read,
    algorithms: &[HashAlgorithm],
    limit: Option<u64>,
    cancel: Option<&AtomicBool>,
    progress: &dyn Fn(u64),
) -> Result<HashOutcome, AppError> {
    let mut hasher = MultiHasher::new(algorithms);
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut total: u64 = 0;
    let mut truncated = false;

    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }
        // 残量が CHUNK_SIZE を下回るときは、その分だけ読む。`limit` を 1 バイトでも
        // 超えて読むと、遅延ストリームの FS では余分な転送が発生する。
        let want = match limit {
            Some(l) => {
                let remaining = l.saturating_sub(total);
                if remaining == 0 {
                    // limit ちょうどで読み終えた。ストリームがまだ続くかは確かめない
                    // （確かめるには 1 バイト読む必要があり、それ自体が余分な転送になる）。
                    truncated = true;
                    break;
                }
                remaining.min(CHUNK_SIZE as u64) as usize
            }
            None => CHUNK_SIZE,
        };
        let n = reader.read(&mut buf[..want]).map_err(AppError::Io)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
        progress(total);
    }

    Ok(HashOutcome {
        hashes: hasher.finish(algorithms),
        bytes_hashed: total,
        truncated,
    })
}

/// 貼り付けられた期待ハッシュ文字列から 16 進値を取り出し、小文字へ正規化する。
///
/// 配布元の公開形式はまちまちなので、実際に出回っている次の形をすべて受ける。
///
/// - 素の 16 進（大文字・小文字どちらも）
/// - `sha256sum` / `md5sum` の出力（`<hex>  <ファイル名>` / バイナリモードの `<hex> *<ファイル名>`）
/// - `certutil -hashfile` の出力（**4 バイトごとに空白で区切られる**ので「最初の語」では取れない）
/// - 証明書ツール由来のコロン / ハイフン区切り（`AB:CD:EF…`）
///
/// 判定は「既知アルゴリズムの桁数（64 / 40 / 32）にちょうど一致する 16 進であること」で、
/// 桁数が合わなければ [`None`]。桁数を見ずに通すと、途中で切れた値を貼っても「不一致」と
/// 表示され、**貼り間違いと改ざんの区別が付かなくなる**。
pub fn parse_expected_hash(input: &str) -> Option<String> {
    // ① 空白区切りの語に、そのまま既知の桁数の 16 進があればそれを採る。ファイル名が
    //    付く形（`<hex>  name`）はこれで解ける。名前側が偶然 16 進に見えても、桁数まで
    //    一致することはまず無い。
    if let Some(token) = input
        .split_whitespace()
        .find(|t| is_hex_of_known_len(t.trim_start_matches('*')))
    {
        return Some(token.trim_start_matches('*').to_ascii_lowercase());
    }

    // ② 区切り文字を落として全体が 1 つの 16 進になる形（certutil のグループ表記、
    //    コロン / ハイフン区切り）。①で解けなかったときだけ試すので、`<hex>  name` の
    //    名前部分を巻き込んで連結してしまうことはない（①が先に当たる）。
    let joined: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':' && *c != '-')
        .collect();
    is_hex_of_known_len(&joined).then(|| joined.to_ascii_lowercase())
}

/// 既知アルゴリズムの桁数にちょうど一致する 16 進文字列か。
fn is_hex_of_known_len(s: &str) -> bool {
    HashAlgorithm::from_hex_len(s.len()).is_some() && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// ハッシュ計算の対象 1 件。
///
/// `size` は一覧が持っている値（`FileItem::size`）で、進捗の総量に使う。実際に読めた量とは
/// ずれうる（一覧を取ってから変わった／クラウドが概算を返した）ので、**正しさを要する用途に
/// 使ってはいけない**。実際にダイジェストへ流した量は [`HashOutcome::bytes_hashed`] が持つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HashTarget {
    pub path: std::path::PathBuf,
    /// 表示名。パスから導けない FS（Google Drive の `gdrive://{id}`）があるので一覧の値を運ぶ（#467 と同じ理由）。
    pub name: String,
    pub size: u64,
}

/// 1 ファイル分の検証結果。
///
/// **失敗も結果として持つ。** 1 件が読めなかった（権限・ロック・ネットワーク断）だけで
/// バッチ全体を捨てると、他のファイルの計算結果まで失われる。ただし握り潰しもしない——
/// エラー文言を持ち回り、その行に何が起きたかを表示する。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHashEntry {
    pub target: HashTarget,
    /// 失敗は表示用の文言として持つ（[`AppError`] は `Clone` できず、UI スレッドへ渡すには
    /// どのみち文字列化が要る）。
    pub outcome: Result<HashOutcome, String>,
    /// デジタル署名（Authenticode）の検証結果（#1240）。
    ///
    /// `None` は**検証していない**——ローカル以外の FS（`WinVerifyTrust` は実ファイルパスを
    /// 要求する）や、検証器を渡さずにハッシュだけを求めた場合。「署名が無い」
    /// （[`SignatureTrust::NoSignature`]）とは別物で、混同すると未検証を「未署名」と
    /// 断定することになる。
    ///
    /// ハッシュと同じ 1 件のまとまりに置くのは、両者が同じ 1 ファイルについての事実で、
    /// 別々の列に分けると突き合わせが呼び出し側の責任になるため（#643 の一覧はこの
    /// エントリ 1 件から行を組み立てる）。
    ///
    /// [`SignatureTrust::NoSignature`]: crate::application::file_signature::SignatureTrust::NoSignature
    pub signature: Option<Result<crate::application::file_signature::SignatureReport, String>>,
}

/// 期待値と計算結果の突き合わせ結果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpectedComparison {
    /// 期待値が未入力。判定は出さない。
    Empty,
    /// 16 進として読めない、または既知アルゴリズムの桁数と一致しない。
    Unrecognized,
    /// 桁数からアルゴリズムは決まったが、その値をこの結果は持っていない
    /// （`algorithms` から外して計算した場合）。
    NotComputed(HashAlgorithm),
    Match(HashAlgorithm),
    Mismatch(HashAlgorithm),
}

/// 期待ハッシュ文字列を計算結果と突き合わせる。
///
/// どのアルゴリズムで比べるかは**桁数から決まる**ので、ユーザーに選ばせない。
pub fn compare_expected(expected: &str, outcome: &HashOutcome) -> ExpectedComparison {
    if expected.trim().is_empty() {
        return ExpectedComparison::Empty;
    }
    let Some(hex) = parse_expected_hash(expected) else {
        return ExpectedComparison::Unrecognized;
    };
    // `parse_expected_hash` が返す時点で桁数は既知のものと一致している。
    let Some(algorithm) = HashAlgorithm::from_hex_len(hex.len()) else {
        return ExpectedComparison::Unrecognized;
    };
    match outcome.get(algorithm) {
        None => ExpectedComparison::NotComputed(algorithm),
        Some(actual) if actual == hex => ExpectedComparison::Match(algorithm),
        Some(_) => ExpectedComparison::Mismatch(algorithm),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 空入力のハッシュ（既知の定数）。3 種とも公開値と突き合わせてある。
    const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const EMPTY_SHA1: &str = "da39a3ee5e6b4b0d3255bfef95601890afd80709";
    const EMPTY_MD5: &str = "d41d8cd98f00b204e9800998ecf8427e";

    /// `"abc"` のハッシュ（RFC/NIST の公開テストベクター）。
    const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const ABC_SHA1: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";
    const ABC_MD5: &str = "900150983cd24fb0d6963f7d28e17f72";

    /// CRC32 の標準検査値（`"123456789"` → 0xCBF43926）。
    #[test]
    fn crc32_matches_known_vector() {
        let mut r: &[u8] = b"123456789";
        let o = hash_stream(&mut r, &[HashAlgorithm::Crc32], None, None, &|_| {}).unwrap();
        assert_eq!(o.get(HashAlgorithm::Crc32), Some("cbf43926"));
    }

    /// CRC32 を `ALL` や桁数判定へ入れると、貼り付け値の判定が 8 桁 16 進を期待値と誤認する。
    #[test]
    fn crc32_is_not_in_all_or_from_hex_len() {
        assert!(!HashAlgorithm::ALL.contains(&HashAlgorithm::Crc32));
        assert_eq!(HashAlgorithm::from_hex_len(8), None);
        assert_eq!(parse_expected_hash("deadbeef"), None);
    }

    fn hash_all(data: &[u8]) -> HashOutcome {
        let mut r = data;
        hash_stream(&mut r, &HashAlgorithm::ALL, None, None, &|_| {}).unwrap()
    }

    /// 公開テストベクターとの一致。自前実装ではなく配線（どのバイト列をどのダイジェストへ
    /// 流しているか）の検証で、3 種を取り違えていれば必ず落ちる。
    #[test]
    fn hashes_match_published_test_vectors() {
        let outcome = hash_all(b"abc");
        assert_eq!(outcome.get(HashAlgorithm::Sha256), Some(ABC_SHA256));
        assert_eq!(outcome.get(HashAlgorithm::Sha1), Some(ABC_SHA1));
        assert_eq!(outcome.get(HashAlgorithm::Md5), Some(ABC_MD5));
        assert_eq!(outcome.bytes_hashed, 3);
        assert!(!outcome.truncated);
    }

    #[test]
    fn empty_input_hashes_to_known_constants() {
        let outcome = hash_all(b"");
        assert_eq!(outcome.get(HashAlgorithm::Sha256), Some(EMPTY_SHA256));
        assert_eq!(outcome.get(HashAlgorithm::Sha1), Some(EMPTY_SHA1));
        assert_eq!(outcome.get(HashAlgorithm::Md5), Some(EMPTY_MD5));
        assert_eq!(outcome.bytes_hashed, 0);
    }

    /// チャンク境界をまたいでも同じ値になること。`CHUNK_SIZE` の倍数ちょうど・その前後を
    /// 通す。**1 パス化の実装で最も壊れやすいのがここ**（チャンクごとに `update` を呼ぶので、
    /// 境界の扱いを誤ると 1 チャンク目だけのダイジェストになる）。
    #[test]
    fn chunk_boundaries_do_not_change_the_digest() {
        for len in [
            CHUNK_SIZE - 1,
            CHUNK_SIZE,
            CHUNK_SIZE + 1,
            CHUNK_SIZE * 2,
            CHUNK_SIZE * 2 + 7,
        ] {
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            // 一括で流した参照値（`Sha256` へ 1 回だけ `update`）と突き合わせる。
            let mut reference = Sha256::new();
            reference.update(&data);
            let expected = hex_lower(&reference.finalize());

            let outcome = hash_all(&data);
            assert_eq!(
                outcome.get(HashAlgorithm::Sha256),
                Some(expected.as_str()),
                "len={len} でチャンク分割の結果が一括計算と食い違う"
            );
            assert_eq!(outcome.bytes_hashed, len as u64);
        }
    }

    /// 要求したアルゴリズムだけを、要求した順で返す。
    #[test]
    fn only_requested_algorithms_are_returned_in_order() {
        let mut r: &[u8] = b"abc";
        let outcome = hash_stream(
            &mut r,
            &[HashAlgorithm::Md5, HashAlgorithm::Sha256],
            None,
            None,
            &|_| {},
        )
        .unwrap();
        assert_eq!(
            outcome
                .hashes
                .iter()
                .map(|h| h.algorithm)
                .collect::<Vec<_>>(),
            vec![HashAlgorithm::Md5, HashAlgorithm::Sha256],
            "要求順のまま返すべき"
        );
        assert_eq!(outcome.get(HashAlgorithm::Sha1), None);
    }

    /// `limit` は「先頭 N バイトだけ」。#879 の段階比較がこの関数のまま使えることの担保で、
    /// **打ち切ったことが `truncated` で分かる**のが要点（先頭一致を全体一致と取り違えない）。
    #[test]
    fn limit_hashes_only_the_head_and_reports_truncation() {
        let data = b"abcdefghij";
        let mut r: &[u8] = data;
        let outcome = hash_stream(&mut r, &HashAlgorithm::ALL, Some(3), None, &|_| {}).unwrap();

        assert_eq!(outcome.get(HashAlgorithm::Sha256), Some(ABC_SHA256));
        assert_eq!(outcome.bytes_hashed, 3);
        assert!(outcome.truncated, "打ち切りは truncated で分かるべき");
    }

    /// `limit` がファイル長以上なら打ち切っていない（`truncated` は立たない）。
    #[test]
    fn limit_beyond_length_is_not_truncated() {
        let mut r: &[u8] = b"abc";
        let outcome = hash_stream(&mut r, &HashAlgorithm::ALL, Some(1000), None, &|_| {}).unwrap();
        assert_eq!(outcome.get(HashAlgorithm::Sha256), Some(ABC_SHA256));
        assert!(!outcome.truncated);
    }

    /// `limit = 0` は 1 バイトも読まない。**読んでから捨てるのでは転送が起きてしまう**ので、
    /// ストリームが未消費のままであることまで見る。
    #[test]
    fn zero_limit_reads_nothing() {
        let mut r: &[u8] = b"abc";
        let outcome = hash_stream(&mut r, &HashAlgorithm::ALL, Some(0), None, &|_| {}).unwrap();
        assert_eq!(outcome.get(HashAlgorithm::Sha256), Some(EMPTY_SHA256));
        assert_eq!(outcome.bytes_hashed, 0);
        assert!(outcome.truncated);
        assert_eq!(r, b"abc", "1 バイトも消費してはならない");
    }

    /// 進捗は累計バイト数で報告され、最後の値が総量と一致する。
    #[test]
    fn progress_reports_cumulative_bytes() {
        let data: Vec<u8> = vec![0u8; CHUNK_SIZE * 2 + 5];
        let seen = Mutex::new(Vec::new());
        let mut r: &[u8] = &data;
        let outcome = hash_stream(&mut r, &[HashAlgorithm::Sha256], None, None, &|n| {
            seen.lock().unwrap().push(n)
        })
        .unwrap();

        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.len(), 3, "チャンクごとに 1 回報告されるべき: {seen:?}");
        assert!(
            seen.windows(2).all(|w| w[0] < w[1]),
            "累計なので単調増加すべき: {seen:?}"
        );
        assert_eq!(seen.last().copied(), Some(outcome.bytes_hashed));
    }

    /// 既に立っているキャンセルは 1 バイトも読まずに抜ける。
    #[test]
    fn cancellation_aborts_before_reading() {
        let cancel = AtomicBool::new(true);
        let mut r: &[u8] = b"abc";
        let err =
            hash_stream(&mut r, &HashAlgorithm::ALL, None, Some(&cancel), &|_| {}).unwrap_err();
        assert!(matches!(err, AppError::OperationCancelled));
        assert_eq!(r, b"abc", "キャンセル時は読み出さない");
    }

    /// 途中でキャンセルが立った場合もチャンク境界で抜ける。
    #[test]
    fn cancellation_aborts_midway() {
        let data: Vec<u8> = vec![0u8; CHUNK_SIZE * 4];
        let cancel = AtomicBool::new(false);
        let mut r: &[u8] = &data;
        let err = hash_stream(
            &mut r,
            &[HashAlgorithm::Sha256],
            None,
            Some(&cancel),
            &|n| {
                if n >= CHUNK_SIZE as u64 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        )
        .unwrap_err();
        assert!(matches!(err, AppError::OperationCancelled));
    }

    /// 読み出しエラーは握り潰さず伝える（途中まで読めた分でハッシュを返すと、
    /// **壊れた値が正しい値の顔で表示される**）。
    #[test]
    fn read_error_is_propagated() {
        struct FailingReader;
        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("boom"))
            }
        }
        let err =
            hash_stream(&mut FailingReader, &HashAlgorithm::ALL, None, None, &|_| {}).unwrap_err();
        assert!(matches!(err, AppError::Io(_)), "実際: {err:?}");
    }

    /// 桁数からアルゴリズムが一意に決まる（UI でユーザーに選ばせない根拠）。
    #[test]
    fn algorithm_is_determined_by_hex_length() {
        assert_eq!(HashAlgorithm::from_hex_len(64), Some(HashAlgorithm::Sha256));
        assert_eq!(HashAlgorithm::from_hex_len(40), Some(HashAlgorithm::Sha1));
        assert_eq!(HashAlgorithm::from_hex_len(32), Some(HashAlgorithm::Md5));
        assert_eq!(HashAlgorithm::from_hex_len(63), None);
        // 桁数が互いに異なることを表そのものから確かめる（片方だけ直して衝突させない）。
        let mut lens: Vec<usize> = HashAlgorithm::ALL.iter().map(|a| a.hex_len()).collect();
        lens.sort_unstable();
        lens.dedup();
        assert_eq!(lens.len(), HashAlgorithm::ALL.len(), "桁数は一意であるべき");
    }

    /// 実際に出回っている貼り付け形式をすべて受ける。
    #[test]
    fn parses_common_published_hash_formats() {
        let upper = ABC_SHA256.to_ascii_uppercase();
        let cases: Vec<(&str, String)> = vec![
            // 素の 16 進（小文字・大文字）
            (ABC_SHA256, ABC_SHA256.to_string()),
            (upper.as_str(), ABC_SHA256.to_string()),
            // 前後の空白・改行
            ("  \r\n", String::new()),
        ];
        for (input, expected) in cases {
            if expected.is_empty() {
                assert_eq!(parse_expected_hash(input), None, "入力: {input:?}");
            } else {
                assert_eq!(
                    parse_expected_hash(input),
                    Some(expected),
                    "入力: {input:?}"
                );
            }
        }

        // `sha256sum` のテキストモード出力（hex 2 空白 ファイル名）
        assert_eq!(
            parse_expected_hash(&format!("{ABC_SHA256}  nextfiler.exe")),
            Some(ABC_SHA256.to_string())
        );
        // `sha256sum -b` のバイナリモード出力（ファイル名に `*` が付く）
        assert_eq!(
            parse_expected_hash(&format!("{ABC_SHA256} *nextfiler.exe")),
            Some(ABC_SHA256.to_string())
        );
        // `certutil -hashfile` は 4 バイトごとに空白で切るので「最初の語」では取れない
        let certutil = ABC_SHA256
            .as_bytes()
            .chunks(8)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            parse_expected_hash(&certutil),
            Some(ABC_SHA256.to_string()),
            "certutil のグループ表記: {certutil}"
        );
        // コロン区切り（証明書ツール由来）
        let colon = ABC_SHA1
            .as_bytes()
            .chunks(2)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join(":");
        assert_eq!(parse_expected_hash(&colon), Some(ABC_SHA1.to_string()));
    }

    /// 桁数が合わない入力は受けない。**途中で切れた値を「不一致」と表示すると、
    /// 貼り間違いと改ざんの区別が付かなくなる**ため、読めないことを読めないと言う。
    #[test]
    fn rejects_values_that_are_not_a_known_hash_length() {
        for input in [
            "",
            "   ",
            "not-a-hash",
            &ABC_SHA256[..63],             // 1 桁足りない
            &format!("{ABC_SHA256}a"),     // 1 桁多い
            &ABC_SHA256.replace('a', "z"), // 16 進でない文字
        ] {
            assert_eq!(parse_expected_hash(input), None, "入力: {input:?}");
        }
    }

    /// ファイル名が偶然 16 進に見えても、hex 側が先に当たる（②へ落ちて連結しない）。
    #[test]
    fn filename_that_looks_hex_does_not_break_parsing() {
        let input = format!("{ABC_SHA256}  deadbeef.bin");
        assert_eq!(parse_expected_hash(&input), Some(ABC_SHA256.to_string()));
    }

    /// 突き合わせは桁数で選んだアルゴリズムに対して行われる。
    #[test]
    fn compares_against_the_algorithm_implied_by_length() {
        let outcome = hash_all(b"abc");

        assert_eq!(
            compare_expected(ABC_SHA256, &outcome),
            ExpectedComparison::Match(HashAlgorithm::Sha256)
        );
        assert_eq!(
            compare_expected(ABC_MD5, &outcome),
            ExpectedComparison::Match(HashAlgorithm::Md5)
        );
        assert_eq!(
            compare_expected(&ABC_SHA1.to_ascii_uppercase(), &outcome),
            ExpectedComparison::Match(HashAlgorithm::Sha1),
            "大文字で貼られても一致と判定すべき"
        );
        assert_eq!(
            compare_expected(EMPTY_SHA256, &outcome),
            ExpectedComparison::Mismatch(HashAlgorithm::Sha256)
        );
        assert_eq!(compare_expected("", &outcome), ExpectedComparison::Empty);
        assert_eq!(
            compare_expected("zzz", &outcome),
            ExpectedComparison::Unrecognized
        );
    }

    /// 計算していないアルゴリズムの期待値は「不一致」ではなく「未計算」。
    /// **不一致と言い切ると、改ざんを疑わせる誤情報になる。**
    #[test]
    fn expected_for_uncomputed_algorithm_is_not_reported_as_mismatch() {
        let mut r: &[u8] = b"abc";
        let outcome = hash_stream(&mut r, &[HashAlgorithm::Sha256], None, None, &|_| {}).unwrap();
        assert_eq!(
            compare_expected(ABC_MD5, &outcome),
            ExpectedComparison::NotComputed(HashAlgorithm::Md5)
        );
    }
}
