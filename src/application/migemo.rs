//! migemo（ローマ字による日本語ファイル名の検索）の辞書とクエリ展開（#864）。
//!
//! 辞書ファイルは同梱しない。ライセンスの都合（C/Migemo 標準辞書は SKK 辞書由来の GPL）で
//! 配布物に含められないため、利用者が置いた辞書を設定で指すと有効になる。辞書が無ければ
//! インクリメンタルサーチは従来どおりの ASCII 前方一致で動く。
//!
//! 読み込み（ファイル I/O とエンコーディング）は `infrastructure::migemo_dict_loader` が持ち、
//! ここはテキストを受け取ってからの純粋な処理だけを扱う（application から infrastructure へは
//! doc リンクであっても向けないので、名前だけ挙げる）。

pub mod candidates;
pub mod dictionary;

pub use candidates::{CandidateSet, MAX_CANDIDATES};
pub use dictionary::MigemoDictionary;
