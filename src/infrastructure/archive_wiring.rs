//! 書庫まわりの配線（#1972）。
//!
//! 書庫ごとの値——エンコーディング（#1502 / #1633）と鍵（#1397）——は、**閲覧側の provider と
//! 書庫 FS の生成器へ同じ `Arc` を配る**ことで成り立っている。ネストした書庫の鍵はとくに
//! 脆い: 生成器が一時パスを同一性の別名として登録し（[`ArchivePassword::alias`]）、provider が
//! その一時パスで引き当てるので、**両者が別の `Arc` を持っていると鍵は届かない**。
//!
//! 違う `Arc` を渡してもコンパイルは通り、テストも緑のままで、症状は「ネストした書庫で鍵を
//! 入れても開かない」＝#1972 そのものへ静かに戻る。配線を組み立てる場所をここ 1 か所にして、
//! **本番（`main`）とテストが同じ関数を通る**ようにしてある。
//!
//! [`ArchivePassword::alias`]: crate::application::archive_password::ArchivePassword::alias

use crate::application::archive_encoding::ArchiveEncoding;
use crate::application::archive_password::ArchivePassword;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use std::sync::Arc;

/// 対応する全形式の provider と、書庫 FS の生成器を**同じ預かり所から**組む。
///
/// 並びは `FileSystemRouter` が先頭一致で評価する順序だが、各 provider の `supports()` は
/// 互いに排他（単体圧縮の側が `.tar.gz` などの複合拡張子を除外する）なので、結果は順序に
/// 依存しない。
pub fn archive_wiring(
    encoding: Arc<ArchiveEncoding>,
    password: Arc<ArchivePassword>,
) -> (
    Vec<Arc<dyn ArchiveProvider>>,
    Box<dyn ArchiveFileSystemFactory>,
) {
    use crate::infrastructure::cab_provider::CabArchiveProvider;
    use crate::infrastructure::gz_provider::GzArchiveProvider;
    use crate::infrastructure::iso_provider::IsoArchiveProvider;
    use crate::infrastructure::lz4_provider::Lz4ArchiveProvider;
    use crate::infrastructure::lzh_provider::LzhArchiveProvider;
    use crate::infrastructure::rar_provider::RarArchiveProvider;
    use crate::infrastructure::sevenz_provider::SevenZArchiveProvider;
    use crate::infrastructure::tar_provider::TarArchiveProvider;
    use crate::infrastructure::xz_provider::XzArchiveProvider;
    use crate::infrastructure::zip_provider::ZipArchiveProvider;
    use crate::infrastructure::zst_provider::ZstArchiveProvider;

    let providers: Vec<Arc<dyn ArchiveProvider>> = vec![
        Arc::new(ZipArchiveProvider::new(encoding.clone()).with_password(password.clone())),
        Arc::new(SevenZArchiveProvider::new(password.clone())),
        Arc::new(TarArchiveProvider),
        Arc::new(RarArchiveProvider::new(password.clone())),
        Arc::new(GzArchiveProvider),
        Arc::new(XzArchiveProvider),
        Arc::new(ZstArchiveProvider),
        Arc::new(Lz4ArchiveProvider),
        Arc::new(CabArchiveProvider),
        Arc::new(IsoArchiveProvider),
        // LZH もエントリ名の文字コードを書庫の中に持たないので、同じ解決器を配る（#1633）。
        // 既定は設定値ではなく provider が申告する CP932（`LZH_DEFAULT_CODE_PAGE`）。
        Arc::new(LzhArchiveProvider::new(encoding)),
    ];
    // 生成器も同じ預かり所を持つ。ネストした書庫の一時パスを同一性の別名として登録するのは
    // 生成の 1 点だけなので（#1972）、ここへ配らないと内側の書庫へ鍵が届かない。
    let factory: Box<dyn ArchiveFileSystemFactory> = Box::new(
        crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl::new(password),
    );
    (providers, factory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_identity::ArchiveIdentity;
    use crate::domain::error::AppError;
    use std::path::{Path, PathBuf};

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name)
    }

    /// **配線が rar の provider へ渡す預かり所は、呼び出し側が渡したものと同じ `Arc` である**
    /// （#2151）。provider 単体のテストは自分で作った預かり所を渡すので、ここで別の `Arc`
    /// （`RarArchiveProvider::default()`）を配ってもそちらは緑のまま——症状は「プロンプトで
    /// 鍵を入れても rar が開かない」で、#1972 が zip / 7z で踏んだ穴と同じ。配線後に預けた鍵で
    /// ヘッダー暗号化 rar が一覧できることで、同じ預かり所を見ていることを固定する。
    #[test]
    fn the_wiring_hands_the_rar_provider_the_shared_password_store() {
        let store = Arc::new(ArchivePassword::new());
        let (providers, _factory) =
            archive_wiring(Arc::new(ArchiveEncoding::default()), store.clone());
        let rar = providers
            .iter()
            .find(|p| p.supported_extensions() == ["rar"])
            .expect("rar の provider が配線に無い");
        let archive_path = fixture_path("rar5_encrypted_headers.rar");

        // 前提: 預ける前は鍵が要る（材料と配線が狙った形になっている）。
        assert!(matches!(
            rar.list_entries(&archive_path, None),
            Err(AppError::ArchivePasswordRequired(_))
        ));

        // 配線の後に、呼び出し側が持つ `Arc` へ預ける——provider が別の預かり所を見ていれば
        // 届かない。
        store.set(
            &ArchiveIdentity::physical(archive_path.clone()),
            Some("password".to_string()),
        );
        let entries = rar
            .list_entries(&archive_path, None)
            .expect("配線後に預けた鍵で一覧できるべき");
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec![".gitignore"]
        );
        assert!(
            rar.exists(&archive_path, Path::new(".gitignore"), None)
                .unwrap()
        );
    }

    /// 尋ねられたら固定の鍵を 1 度だけ返す source。
    struct FixedKeySource(&'static str);

    impl crate::domain::file_system::ArchivePasswordSource for FixedKeySource {
        fn password(&self, _archive_path: &Path, _retry: bool) -> Option<String> {
            Some(self.0.to_string())
        }
        fn accept(&self, _archive_path: &Path, _password: &str) {}
    }

    /// **`archive_wiring` が組み立てる factory は、呼び出し側が渡した `store` と同じ `Arc` を
    /// `ArchiveFileSystem` へ持たせる**（#2187）。ここで別の `Arc` を持たせると、
    /// `open_read_with_password` が呼び出し側の預かり所を見ずに毎回尋ね続ける
    /// （#2151 / #1972 と同型の配線ミス）。
    ///
    /// 材料は rar4（`-p`、ヘッダー平文）——一覧までは鍵なしで通り、本文を読む
    /// `open_read_with_password` だけが鍵を要求するので、この入口が実際に呼び出し側の預かり所を
    /// 引いていることを固定できる。
    #[test]
    fn factory_hands_the_shared_store_to_the_archive_fs() {
        let store = Arc::new(ArchivePassword::new());
        let (providers, factory) =
            archive_wiring(Arc::new(ArchiveEncoding::default()), store.clone());
        let rar_provider = providers
            .iter()
            .find(|p| p.supported_extensions() == ["rar"])
            .expect("rar の provider が配線に無い")
            .clone();
        let archive_path = fixture_path("rar4_encrypted_files.rar");

        let fs = factory.create(archive_path.clone(), rar_provider, Vec::new(), None);

        let source = FixedKeySource("unrar");
        let mut buf = Vec::new();
        std::io::Read::read_to_end(
            &mut fs
                .open_read_with_password(Path::new(".gitignore"), Some(&source))
                .expect("鍵を尋ねて読めるはず"),
            &mut buf,
        )
        .expect("read failed");

        assert_eq!(buf, b"target\nCargo.lock\n");
        assert_eq!(
            store.password_for_identity(&ArchiveIdentity::physical(archive_path)),
            Some("unrar".to_string()),
            "呼び出し側が渡した store へ鍵が預かられていない"
        );
    }

    /// **鍵の導線（`accepts_password`）を申告する形式の顔ぶれを固定する**（#2177）——
    /// 本番の配線で `ArchivePassword` を受け取っている zip / 7z / rar の 3 つと過不足なく一致
    /// すること。
    ///
    /// 見ているのは**申告**であって、配線が実際に預かり所を渡したかではない（そちらは rar を
    /// 上の `the_wiring_hands_the_rar_provider_the_shared_password_store` が実測している）。
    /// 対応形式が増えたときに `accepts_password` の上書きだけ書き忘れると、鍵を入れる導線
    /// （明示コマンド／プレビューの案内）が出し分けの根拠を失って黙って出なくなる。逆に、
    /// 鍵を引かない形式が誤って `true` を申告すると、開けない書庫に導線だけ出る。どちらも
    /// この固定値との食い違いで赤になる。
    #[test]
    fn every_provider_that_reads_the_password_store_accepts_a_password() {
        let (providers, _factory) = archive_wiring(
            Arc::new(ArchiveEncoding::default()),
            Arc::new(ArchivePassword::new()),
        );
        let accepting: std::collections::BTreeSet<&str> = providers
            .iter()
            .filter(|p| p.accepts_password())
            .map(|p| p.supported_extensions()[0])
            .collect();
        assert_eq!(
            accepting,
            std::collections::BTreeSet::from(["zip", "7z", "rar"]),
            "鍵を引く provider の申告が過不足している: {accepting:?}"
        );
    }
}
