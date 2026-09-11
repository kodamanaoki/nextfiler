//! 自分自身のソースを読んで書き方を縛るテストのための、共通の読み込み入口（#2039）。
//!
//! `include_str!` はバイト列をそのまま渡す。作業ツリーが CRLF の機械（`core.autocrlf=true`）
//! では、`"\n}\n"` のような LF 前提のパターンを直に `include_str!` の結果に適用すると何にも
//! 当たらない。CI は常に LF で動くので緑のまま、開発機だけが赤くなる。そのとき落ちるのは
//! 検査対象そのものではなく後段の `expect` になるので、「壊れていることには気付けるが理由が
//! 分からない」形になる。
//!
//! 作業ツリー自体は `.gitattributes`（`* text=auto eol=lf`）で LF に固定してあるが、宣言より
//! 前に作った checkout（再展開するまで CRLF のまま）やエディターが CRLF で作った新規ファイルには
//! 効かない。だから読む側でも均す——`source_of!` は必ず LF に均してから返す。直に
//! `include_str!("….rs")` していないことは `tests/source_reading_eol_test.rs` が走査で押さえる。

/// `$file` の中身を、CRLF を LF へ均して返す。
///
/// `include_str!` の相対パスは**マクロの呼び出し元ファイル**基準で解決される
/// （`macro_rules!` は呼び出し位置＝`source_callsite` を継承する）ので、各テストは
/// これまでどおり自分の名前（例: `"job_list.rs"`）を渡せる。
#[macro_export]
macro_rules! source_of {
    ($file:literal) => {
        ::std::primitive::str::replace(include_str!($file), "\r\n", "\n")
    };
}

#[cfg(test)]
mod tests {
    /// フィクスチャが CRLF のままであることと、`source_of!` が確かにそれを LF へ均すこと。
    ///
    /// 1 つ目の assert が落ちたら「フィクスチャが CRLF でなくなった」（`.gitattributes` の
    /// `-text` 宣言が外れた、または working tree の再展開で潰れた）ことを意味し、この検査
    /// 自体が何も検証していない状態になる。2 つ目が落ちたら `source_of!` が均していない。
    #[test]
    fn the_funnel_strips_carriage_returns() {
        let raw = include_str!("fixtures/crlf_sample.txt");
        assert!(
            raw.contains("\r\n}\r\n"),
            "フィクスチャが CRLF でない（`.gitattributes` の `-text` 宣言か作業ツリーの展開を\
             確認すること）。これが崩れるとこのテストは何も検証しなくなる: {raw:?}"
        );

        let leveled = crate::source_of!("fixtures/crlf_sample.txt");
        assert!(
            !leveled.contains('\r'),
            "source_of! が \\r を取り切れていない: {leveled:?}"
        );
        assert!(
            leveled.contains("\n}\n"),
            "source_of! の結果に LF の \"\\n}}\\n\" が含まれない: {leveled:?}"
        );
    }
}
