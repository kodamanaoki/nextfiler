use crate::application::job_manager::JobManager;
use crate::application::tree_item_model::TreeItemModel;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::components::specs::{
    DriveBarOperation, ListViewOperation, TreeViewOperation,
};
use crate::presentation::components::status_bar::StatusBar;
use crate::presentation::components::toolbar::Toolbar;
use crate::presentation::itemviews::item_list_view::ItemListView;
use crate::presentation::windows::window_state::DirectoryListingController;
use crate::presentation::windows::window_state::OmnibarController;
use crate::presentation::windows::window_state::TreeController;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;

pub struct MainWindowInitializer;

impl MainWindowInitializer {
    /// ツリーのルートノード群（シェル名前空間ルート・This PC ドライブ・各クラウドルート）を
    /// オーナードロー統一ビュー（tree モード）へ構築する。#480 Phase G-3。
    ///
    /// ネイティブ TreeView の逐次 `insert_item` に代わり、ルートを `TreeItemModel` として
    /// 一括 `set_model` し、返ったノードハンドルへ VirtualPath・実アイコン・（クラウドは）
    /// カスタム SVG アイコンを割り当てる。クラウドルートはロール解決対象から外す (#477)。
    fn build_tree_roots(state: &mut WindowState, tv: &dyn TreeViewOperation) {
        use crate::application::item_model::IconRef;
        use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
        use crate::infrastructure::devices_root_filesystem::{DEVICES_ROOT_PATH, device_root_url};
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
        use crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::infrastructure::synced_folders_filesystem::{SYNCED_ROOT_PATH, synced_folders};
        use crate::infrastructure::system_icon::resolve_icon;
        use crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH;
        use crate::infrastructure::wpd_filesystem::connected_devices;
        use crate::infrastructure::wsl_root_filesystem::{WSL_ROOT_PATH, wsl_distributions};

        // アイコン取得のチューニング（#1374）。ここはツリー構築＝**UI スレッド**なので、
        // 「ネットワークパスのみ簡易」を選んだ利用者のピン留め・ドライブでシェル API を
        // 撃たない。`state` の可変借用より前に複製を取る（学習結果は共有される）。
        let icon_tuning = state.ui.icons.clone();
        // ディレクトリの実パスを 1 件解決する短縮形（このスコープの全呼び出しが通る）。
        let dir_icon = |path: &std::path::Path| {
            resolve_icon(path, FileType::Directory, "", false, &icon_tuning)
        };

        // 再構築（設定変更等）に備え、旧モデルに紐づくノードの台帳を掃除する。
        // `set_model` でアリーナ index が振り直されるため、古いハンドルを残すと
        // 別ノードへ誤って解決される恐れがある。初回構築時は空なので no-op。
        state.ui.tree_view_state.item_map.clear();
        state.ui.tree_view_state.resolved_role_handles.clear();
        state.ui.tree_view_state.in_flight_expansions.clear();
        state.ui.tree_view_state.in_flight_role_jobs.clear();
        // ノードハンドル依存の台帳はここで全部捨てる。再取得の記録（#1306）だけ残すと、
        // 現在 URL が同じままクラウド構成を再構築したときに `reload_target` が一致して
        // クリアされず、**再利用された数値ハンドル**が別ノードの「取り直し済み」として
        // 扱われて必要な Reload が抑止される（レビュー指摘）。
        state.ui.tree_view_state.reload_target = None;
        state.ui.tree_view_state.reloaded_ancestors.clear();
        state.ui.tree_view_state.pending_parent_reloads.clear();

        // ノード 1 件分の仕様: 表示名・パス・VirtualPath・初期 iIcon・
        // アイコン確定済みでロール解決対象から外すか（SVG カスタム/疑似パス #477）。
        struct RootSpec {
            item: FileItem,
            vpath: VirtualPath,
            icon: IconRef,
            resolved: bool,
        }

        let mut specs: Vec<RootSpec> = Vec::new();

        // 設定は複数のセクション（タグの有無 #1318 / クラウドの有効サービス #639 /
        // 見出しの折りたたみ #659）が見るため、specs を組む前に 1 度だけ読む。
        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();

        // SVG をカスタムアイコンとして追加する（ビュー内キャッシュ付き。再構築で成長しない）。
        // ピン留め見出し（114）・クラウド見出し/サービス（113/107-112）で共用する。
        // カスタム（SVG）アイコンにシェルのオーバーレイ（#898）は付かない。
        let load_cloud_icon =
            |res_id: u16| -> IconRef { IconRef::plain(tv.custom_icon_from_svg(res_id, None)) };
        // セクション見出しのアイコン索引を section_header_icon の単一ソースから解決する
        // （タブアイコンと同じ対応表を共有 #664）。drives:// は PC シェルアイコンを流用する。
        let header_icon = |path: &str| -> IconRef {
            use crate::presentation::icon_helper::SectionHeaderIcon;
            match crate::presentation::icon_helper::section_header_icon(path) {
                Some(SectionHeaderIcon::Svg { res_id, .. }) => {
                    IconRef::plain(tv.custom_icon_from_svg(res_id, None))
                }
                Some(SectionHeaderIcon::ShellFolder(parsing_name)) => {
                    dir_icon(std::path::Path::new(parsing_name))
                }
                // 専用 SVG を持たない見出し（デバイス）。システムイメージリストの索引で持つので
                // ツリーを作り直してもカスタムリストが育たない。
                Some(SectionHeaderIcon::Stock(siid)) => {
                    match crate::presentation::icon_helper::stock_icon_system_index(siid) {
                        Some(index) => IconRef::plain(index),
                        None => IconRef::plain(
                            crate::infrastructure::system_icon::get_file_icon_index_virtual(
                                &FileType::Directory,
                                "",
                            ),
                        ),
                    }
                }
                None => IconRef::plain(
                    crate::infrastructure::system_icon::get_file_icon_index_virtual(
                        &FileType::Directory,
                        "",
                    ),
                ),
            }
        };

        // 1) ホーム — カード型ホーム画面（`home://` 疑似 FS, #681）。
        //    #656 では UsersFiles シェルフォルダー（`::{59031a47-...}`）を流用してユーザー
        //    フォルダーを一覧していたが、#681 でホームはドライブ／ピン留め／最近のカード
        //    ページになったため、ノードの行き先を疑似ルートへ移す。ユーザーフォルダー
        //    （デスクトップ/ダウンロード/ドキュメント）は `pinned://` の既定ピンとして
        //    引き続きツリーから辿れる。アイコンは従来どおり UsersFiles のものを流用する
        //    （`header_icon` 経由 = `section_header_icon` の単一ソース）。
        //    子は持たない（`build_home_children` は常に空）ので展開トグルは出ない。
        specs.push(RootSpec {
            item: FileItem::new(
                crate::fl!("tree-home"),
                std::path::PathBuf::from(HOME_ROOT_PATH),
                FileType::Directory,
                0,
                None,
                0,
            ),
            vpath: VirtualPath::Physical(std::path::PathBuf::from(HOME_ROOT_PATH)),
            icon: header_icon(HOME_ROOT_PATH),
            resolved: true,
        });

        // 1.5) ピン留め — セクション見出し（pinned:// 疑似 FS, #657）。ホーム直下に配置。
        //    ピンが 0 件でも見出しは常時表示する（Files.app の Favorites と同じ主要セクション扱い）。
        //    配下は各ピンの実体（ローカル/クラウド）。サービスルートのピンはブランド SVG、
        //    ローカルは通常フォルダーとしてロール解決（resolved=false）に委ね、クラウドの
        //    サブフォルダーは実パス解決できないため固定フォルダーアイコンにする。
        //    表示名/アイコンのシェル解決は実パスへアクセスするため、切断ドライブ・未準備
        //    メディアのピンで UI スレッドがブロックしないよう FAILCRITICALERRORS で包む
        //    （drives:// の列挙と同じガード, #657 レビュー）。
        let pinned_children: Vec<RootSpec> =
            crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
                state
                    .services
                    .cloud_fs
                    .pinned_folder_manager()
                    .map(|mgr| mgr.get())
                    .unwrap_or_default()
                    .iter()
                    .map(|path| {
                        let vpath = VirtualPath::from_string(path);
                        let name =
                            crate::infrastructure::pinned_root_filesystem::pinned_display_name(
                                path,
                            );
                        let (icon, resolved) = match crate::application::navigator::service_svg_id(
                            path,
                        ) {
                            Some(res_id) => (load_cloud_icon(res_id), true),
                            // WSL のディストリビューション共有をピン留めしている場合は、
                            // 実 UNC をシェル API へ渡さず固定フォルダーアイコンにする
                            // （`SHGetFileInfoW` が 9P マウントを起こしてディストリビュー
                            // ションを起動してしまう。ロール解決も外す, #658）。
                            None if crate::domain::virtual_path::is_wsl_distro_root(
                                &vpath.to_path_buf(),
                            ) =>
                            {
                                (
                                    IconRef::plain(
                                        crate::infrastructure::system_icon::get_file_icon_index_virtual(
                                            &FileType::Directory,
                                            "",
                                        ),
                                    ),
                                    true,
                                )
                            }
                            None if matches!(vpath, VirtualPath::Physical(_)) => {
                                (dir_icon(&vpath.to_path_buf()), false)
                            }
                            None => (
                                IconRef::plain(
                                    crate::infrastructure::system_icon::get_file_icon_index_virtual(
                                        &FileType::Directory,
                                        "",
                                    ),
                                ),
                                true,
                            ),
                        };
                        RootSpec {
                            item: FileItem::new(
                                name,
                                vpath.to_path_buf(),
                                FileType::Directory,
                                0,
                                None,
                                0,
                            ),
                            vpath,
                            icon,
                            resolved,
                        }
                    })
                    .collect()
            });
        let pinned_idx = specs.len();
        specs.push(RootSpec {
            item: FileItem::new(
                crate::fl!("tree-section-pinned"),
                std::path::PathBuf::from(PINNED_ROOT_PATH),
                FileType::Directory,
                0,
                None,
                0,
            ),
            vpath: VirtualPath::Physical(std::path::PathBuf::from(PINNED_ROOT_PATH)),
            icon: header_icon(PINNED_ROOT_PATH),
            resolved: true,
        });

        // 1.6) タグ — セクション見出し（tag:// 疑似 FS, #1318）。ピン留めの直後に置く
        //    （「場所に依らない整理軸」を上、実在の入れ物を下、というスキームレジストリの
        //    表示順と同じ並び）。子は定義済みタグで、行き先は `tag://{id}`。
        //
        //    **子は `build_tag_children` から引く。** `tag://` を ListView で開いたときの
        //    合成リスティングと同一ソースにするためで、ツリーと一覧で並び・件数が食い違わない
        //    （`pinned://` と同じ作法, #657 / #664）。
        //
        //    タグが 0 件でも見出しは出す（ピン留めと同じ）。`[tags] enabled = false` は
        //    利用者自身の明示的なオプトアウトなので、そのときだけ節ごと出さない——バッジも列も
        //    メニューも止まっている状態で、ツリーにだけタグが残るのは説明が付かない。
        //
        //    ノードは疑似パスなのでロール解決へ回さず（resolved=true）、見出しと同じ値札 SVG を
        //    **そのタグの色で焼いて**当てる（#1771）。どの絵をどの色で焼くかは
        //    `TreeController::tag_node_icon` が決め、`tag://` の一覧の行と同じ答えを見る。
        //
        //    **起動時はここで色が付かないことがある。** 色表（`TagState`）を組むのは
        //    `LayoutController::apply_theme_all` で、`WM_CREATE` の中で走るこの関数より後
        //    ——そのときは素の値札で焼き、直後の `apply_theme_all` が焼き直す（あちらが
        //    `refresh_tag_section` を通す）。設定変更やドライブ着脱の `rebuild_tree_roots`
        //    から来たときは色表が既にあるので、その場で色が付く。
        let tags_enabled = config.tags_enabled();
        // 色表は `Arc` の写しなので clone しても実体は 1 つ。`state` の可変借用と重ねない
        // ために、子を組む前に取り出しておく。
        let tag_state = state.ui.tags.clone();
        let tag_children: Vec<RootSpec> = if tags_enabled {
            crate::infrastructure::tag_aggregate_filesystem::build_tag_children(
                &state.services.cloud_fs.tag_manager(),
            )
            .into_iter()
            .map(|item| {
                let path_str = item.path.to_string_lossy().to_string();
                let vpath = VirtualPath::from_string(&path_str);
                RootSpec {
                    item,
                    vpath,
                    icon: crate::presentation::windows::window_state::TreeController::tag_node_icon(
                        tv, &tag_state, &path_str,
                    ),
                    resolved: true,
                }
            })
            .collect()
        } else {
            Vec::new()
        };
        let tag_idx = if tags_enabled {
            let idx = specs.len();
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-section-tags"),
                    std::path::PathBuf::from(TAG_ROOT_PATH),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from(TAG_ROOT_PATH)),
                icon: header_icon(TAG_ROOT_PATH),
                resolved: true,
            });
            Some(idx)
        } else {
            None
        };

        // 2) ドライブ — セクション見出し（drives:// 疑似 FS）。旧「PC」ノードの置き換えで、
        //    アイコンは PC シェルフォルダーのシステムアイコンを流用する。
        let drives_idx = specs.len();
        specs.push(RootSpec {
            item: FileItem::new(
                crate::fl!("tree-section-drives"),
                std::path::PathBuf::from(DRIVES_ROOT_PATH),
                FileType::Directory,
                0,
                None,
                0,
            ),
            vpath: VirtualPath::Physical(std::path::PathBuf::from(DRIVES_ROOT_PATH)),
            icon: header_icon(DRIVES_ROOT_PATH),
            resolved: true,
        });

        // クラウドセクションの子。設定で有効化されたサービスのみ表示する（#639）。
        // 認証状態は問わず、enabled なサービスは未ログインでも表示する。
        // セクション見出しの折りたたみ状態を復元する（#659）。config は「折りたたみ側」だけを
        // 保持するため、**一覧に無いセクションは既定＝展開**になる。クラウド無効化やセクション
        // 追加で構成が変わっても、欠損キーは自動的に展開へフォールバックする。
        let collapsed_sections: std::collections::HashSet<&str> = config
            .window
            .collapsed_tree_sections
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(String::as_str)
            .collect();
        // セクション見出しは折りたたみ指定が無いときだけ展開する。ノードの初期状態は未展開の
        // ため、展開しないこと自体が「折りたたみ」の復元になる（子は取り付け済みで隠れるだけ）。
        // `root_path` は保存側（`collect_collapsed_sections`）が返すキーと一致していなければ
        // ならないため、両者が突き合わせている `*_ROOT_PATH` 定数を必ず渡す（リテラル直書きは
        // 片側だけずれても気づけない）。
        let expand_section = |root_path: &str, node: usize| {
            if !collapsed_sections.contains(root_path) {
                tv.expand_node(node);
            }
        };

        // クラウドサービスの定義（ラベル/ルートパス/SVG/有効判定）は cloud:// の合成
        // リスティングと共有の単一ソース（cloud_services）から引く。
        let cloud_children: Vec<RootSpec> = crate::application::navigator::cloud_services()
            .iter()
            .filter(|svc| (svc.enabled)(&config))
            .map(|svc| RootSpec {
                item: FileItem::new(
                    (svc.label)(),
                    std::path::PathBuf::from(svc.root_path),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: (svc.root_vpath)(),
                icon: load_cloud_icon(svc.svg_res_id),
                resolved: true,
            })
            .collect();

        // 3) クラウドドライブ — セクション見出し（cloud:// 疑似 FS）。
        //    全サービス無効ならセクション自体を表示しない（#639 と整合）。
        let cloud_idx = if cloud_children.is_empty() {
            None
        } else {
            let idx = specs.len();
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-section-cloud"),
                    std::path::PathBuf::from(CLOUD_ROOT_PATH),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from(CLOUD_ROOT_PATH)),
                icon: header_icon(CLOUD_ROOT_PATH),
                resolved: true,
            });
            Some(idx)
        };

        // 3.5) 同期フォルダー — セクション見出し（sync:// 疑似 FS, #1508）。子は検出済みの
        //    実パス（OneDrive・Dropbox 等の同期ルート）。0 件ならセクション自体を出さない。
        //    子のアイコンはピン留めの実パス子と同じ規則（初期値は resolve_icon、resolved=false で
        //    ロール解決にシェルのアイコンへ上書きさせる）。
        let synced_children: Vec<RootSpec> = synced_folders()
            .into_iter()
            .map(|f| RootSpec {
                item: FileItem::new(f.name, f.path.clone(), FileType::Directory, 0, None, 0),
                icon: dir_icon(&f.path),
                vpath: VirtualPath::Physical(f.path),
                resolved: false,
            })
            .collect();
        let synced_idx = if synced_children.is_empty() {
            None
        } else {
            let idx = specs.len();
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-section-synced"),
                    std::path::PathBuf::from(SYNCED_ROOT_PATH),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from(SYNCED_ROOT_PATH)),
                icon: header_icon(SYNCED_ROOT_PATH),
                resolved: true,
            });
            Some(idx)
        };

        // 4) WSL — セクション見出し（wsl:// 疑似 FS, #658）。子は登録済みディストリビューション。
        //    WSL 未導入（＝ 0 件）ならセクション自体を出さない（クラウド全無効と同じ扱い）。
        //    列挙はレジストリ読み取りだけなので、未導入環境でも起動時間に効かない。
        //    子ノードは resolved=true ＋汎用フォルダーアイコンにする。実 UNC パスへ
        //    シェル API を投げるとロール解決が 9P マウントを起こし、docker-desktop まで
        //    含めた全ディストリビューションが起動時に立ち上がってしまう。
        let wsl_children: Vec<RootSpec> = wsl_distributions()
            .into_iter()
            .map(|d| RootSpec {
                item: FileItem::new(d.name, d.unc_path.clone(), FileType::Directory, 0, None, 0),
                vpath: VirtualPath::Physical(d.unc_path),
                icon: IconRef::plain(
                    crate::infrastructure::system_icon::get_file_icon_index_virtual(
                        &FileType::Directory,
                        "",
                    ),
                ),
                resolved: true,
            })
            .collect();
        let wsl_idx = if wsl_children.is_empty() {
            None
        } else {
            let idx = specs.len();
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-section-wsl"),
                    std::path::PathBuf::from(WSL_ROOT_PATH),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from(WSL_ROOT_PATH)),
                icon: header_icon(WSL_ROOT_PATH),
                resolved: true,
            });
            Some(idx)
        };

        // 4.5) デバイス — セクション見出し（devices:// 疑似 FS, #1401）。子は起動時につながっている
        //    WPD（MTP/PTP）デバイスで、行き先は `wpd://<名前>/`。WSL と違い **0 台でも見出しは出す**
        //    （デバイスは起動後に抜き差しされ、見出しが入口になる）。列挙は OS の PnP 一覧を読むだけで
        //    デバイスとは通信しない。子は resolved=true ＋ストックアイコンにする（`wpd://` は
        //    ロール解決に回しても実パスを持たない）。
        let device_icon = IconRef::plain(
            crate::presentation::icon_helper::stock_icon_system_index(
                crate::presentation::icon_helper::DEVICE_STOCK_ICON,
            )
            .unwrap_or_else(|| {
                crate::infrastructure::system_icon::get_file_icon_index_virtual(
                    &FileType::Directory,
                    "",
                )
            }),
        );
        let device_children: Vec<RootSpec> = connected_devices()
            .into_iter()
            .map(|d| RootSpec {
                item: FileItem::new(
                    d.name.clone(),
                    std::path::PathBuf::from(device_root_url(&d.name)),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Wpd {
                    device: d.name,
                    path: "/".to_string(),
                },
                icon: device_icon,
                resolved: true,
            })
            .collect();
        let devices_idx = specs.len();
        specs.push(RootSpec {
            item: FileItem::new(
                crate::fl!("tree-section-devices"),
                std::path::PathBuf::from(DEVICES_ROOT_PATH),
                FileType::Directory,
                0,
                None,
                0,
            ),
            vpath: VirtualPath::Physical(std::path::PathBuf::from(DEVICES_ROOT_PATH)),
            icon: header_icon(DEVICES_ROOT_PATH),
            resolved: true,
        });

        // 5) ネットワーク / 6) ごみ箱 — 単独シェルノードのまま末尾配置。
        let shell_tail_roots: [(&str, String); 2] = [
            (
                crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME,
                crate::fl!("shell-network"),
            ),
            (
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME,
                crate::fl!("shell-recycle-bin"),
            ),
        ];
        for (parsing_name, fallback) in &shell_tail_roots {
            let path = std::path::PathBuf::from(parsing_name);
            let display_name = state
                .services
                .shell_fs
                .get_display_name(&path)
                .unwrap_or_else(|| fallback.clone());
            let icon = dir_icon(&path);
            specs.push(RootSpec {
                item: FileItem::new(display_name, path, FileType::Directory, 0, None, 0),
                vpath: VirtualPath::Shell(parsing_name.to_string()),
                icon,
                resolved: false,
            });
        }

        // ルートをモデルへ一括投入し、入力順のノードハンドルを得る。
        let roots: Vec<FileItem> = specs.iter().map(|s| s.item.clone()).collect();
        tv.set_model(Box::new(TreeItemModel::new(roots)));
        let root_handles = tv.root_nodes();

        // ノード台帳登録の共通処理（ルート/セクション子で同一）。
        let register = |state: &mut WindowState, node, spec: &RootSpec| {
            if spec.icon.index >= 0 {
                tv.apply_resolved_icon_for_node(node, spec.icon);
            }
            state
                .ui
                .tree_view_state
                .item_map
                .insert(node, spec.vpath.clone());
            // SVG カスタムアイコン設定済み・疑似パスのノードはロール解決対象から外す (#477)。
            if spec.resolved {
                state.ui.tree_view_state.resolved_role_handles.insert(node);
            }
        };

        for (node, spec) in root_handles.iter().zip(specs.iter()) {
            register(state, *node, spec);
        }

        // ドライブセクション直下にドライブを展開済みで追加する。
        if let Some(&drives_node) = root_handles.get(drives_idx)
            && let Ok(drives) = state.services.file_system.list_drives()
        {
            let drive_items: Vec<FileItem> = drives
                .iter()
                .map(|d| {
                    FileItem::new(
                        d.clone(),
                        std::path::PathBuf::from(d),
                        FileType::Directory,
                        0,
                        None,
                        0,
                    )
                })
                .collect();
            let drive_icons: Vec<IconRef> = drives
                .iter()
                .map(|d| dir_icon(std::path::Path::new(d)))
                .collect();
            let drive_vpaths: Vec<VirtualPath> = drives
                .iter()
                .map(|d| VirtualPath::Physical(std::path::PathBuf::from(d)))
                .collect();
            let handles = tv.set_children(drives_node, drive_items);
            for ((node, vpath), icon) in handles.iter().zip(drive_vpaths).zip(drive_icons) {
                if icon.index >= 0 {
                    tv.apply_resolved_icon_for_node(*node, icon);
                }
                state.ui.tree_view_state.item_map.insert(*node, vpath);
            }
            expand_section(DRIVES_ROOT_PATH, drives_node);
        }

        // ピン留めセクション直下にピンを config 順で展開済みで追加する（#657）。
        // 名前ソートせず挿入順を保つ（set_children_ordered）。各ピンノードは通常フォルダーと
        // 同じく展開・ナビゲート可能で、ロール解決対象（resolved=false のもの）はアイコンが
        // 非同期解決される。
        if let Some(&pinned_node) = root_handles.get(pinned_idx) {
            let items: Vec<FileItem> = pinned_children.iter().map(|s| s.item.clone()).collect();
            let handles = tv.set_children_ordered(pinned_node, items);
            for (node, spec) in handles.iter().zip(pinned_children.iter()) {
                register(state, *node, spec);
            }
            expand_section(PINNED_ROOT_PATH, pinned_node);
        }

        // タグセクション直下に定義済みタグを展開済みで追加する（#1318）。
        // 並びは定義順（作成順）＝`build_tag_children` が返す順なので名前ソートしない。
        if let Some(idx) = tag_idx
            && let Some(&tag_node) = root_handles.get(idx)
        {
            let items: Vec<FileItem> = tag_children.iter().map(|s| s.item.clone()).collect();
            let handles = tv.set_children_ordered(tag_node, items);
            for (node, spec) in handles.iter().zip(tag_children.iter()) {
                register(state, *node, spec);
                // **タグのノードは末端にする。** 種別がディレクトリなので放っておくと展開
                // トグルが出るが、その先は `tag://{id}` の集約＝実体ではなくビューで、
                // ツリーの展開（`load_tree_children`）はローカル FS へ流れて必ず空になる。
                // 空の子を取り付けて「ロード済み・子 0 件」にすると三角自体が消える。
                // Finder / Files のサイドバーでもタグは選ぶだけの末端で、降りる対象ではない。
                tv.set_children(*node, Vec::new());
            }
            expand_section(TAG_ROOT_PATH, tag_node);
        }

        // クラウドセクション直下に有効サービスを展開済みで追加する。
        if let Some(idx) = cloud_idx
            && let Some(&cloud_node) = root_handles.get(idx)
        {
            let items: Vec<FileItem> = cloud_children.iter().map(|s| s.item.clone()).collect();
            // サービスの固定配置（SharePoint→OneDrive→GD→Dropbox→Box）を保つため
            // 名前ソートしない固定順で取り付ける（#656）。
            let handles = tv.set_children_ordered(cloud_node, items);
            for (node, spec) in handles.iter().zip(cloud_children.iter()) {
                register(state, *node, spec);
            }
            expand_section(CLOUD_ROOT_PATH, cloud_node);
        }

        // 同期フォルダー節の直下へ検出済みの同期ルートを展開済みで追加する（#1508）。
        // 並び（表示名順）は synced_folders() 側で決まっているため名前ソートしない。
        if let Some(idx) = synced_idx
            && let Some(&synced_node) = root_handles.get(idx)
        {
            let items: Vec<FileItem> = synced_children.iter().map(|s| s.item.clone()).collect();
            let handles = tv.set_children_ordered(synced_node, items);
            for (node, spec) in handles.iter().zip(synced_children.iter()) {
                register(state, *node, spec);
            }
            expand_section(SYNCED_ROOT_PATH, synced_node);
        }

        // WSL セクション直下にディストリビューションを展開済みで追加する（#658）。
        // 並び（名前昇順）は wsl_distributions() 側で決まっているため名前ソートしない。
        if let Some(idx) = wsl_idx
            && let Some(&wsl_node) = root_handles.get(idx)
        {
            let items: Vec<FileItem> = wsl_children.iter().map(|s| s.item.clone()).collect();
            let handles = tv.set_children_ordered(wsl_node, items);
            for (node, spec) in handles.iter().zip(wsl_children.iter()) {
                register(state, *node, spec);
            }
            expand_section(WSL_ROOT_PATH, wsl_node);
        }

        // デバイスセクション直下に、つながっている WPD デバイスを展開済みで追加する（#1401）。
        // 並び（PnP ID 順）は connected_devices() 側で決まっているため名前ソートしない。
        if let Some(&devices_node) = root_handles.get(devices_idx) {
            let items: Vec<FileItem> = device_children.iter().map(|s| s.item.clone()).collect();
            let handles = tv.set_children_ordered(devices_node, items);
            for (node, spec) in handles.iter().zip(device_children.iter()) {
                register(state, *node, spec);
            }
            expand_section(DEVICES_ROOT_PATH, devices_node);
        }
    }

    /// ツリーのルートノードを再構築する（設定変更でクラウドの有効/無効が
    /// 変わったときに呼ぶ）。`build_tree_roots` は `&mut state` と
    /// `&dyn TreeViewOperation` を同時に取るため、view を一旦 take して借用衝突を避ける。
    pub fn rebuild_tree_roots(state: &mut WindowState) {
        if let Some(view) = state.ui.tree_view_state.view.take() {
            Self::build_tree_roots(state, view.as_ref());
            state.ui.tree_view_state.view = Some(view);
            // モデルが作り直されると絞り込みが失われるので、ツリー絞り込み中なら掛け直す（#1447）。
            OmnibarController::reapply_tree_filter(state);
            // 作り直しでロックした選択ノードは消えるので、ツリー選択のロックも外す（#1898）。
            // 揃え直しは呼び出し側の `PanelHost::reload` が担う（ロック中だと素通りする）。
            TreeController::release_lock_without_realign(state);
        }
    }

    /// config の `window.expanded_tree_nodes`（#1456）を
    /// [`TreeViewState::pending_expansions`](crate::presentation::windows::window_state::TreeViewState::pending_expansions)
    /// へ積む。起動時に 1 回だけ呼ぶ。
    ///
    /// 門は保存側と**同じ関数**（[`TreeController::is_persistable_expansion_path`]）を通す。
    /// config は手で書けるので、保存側だけに置いた門では塞げない——クラウドやネットワークの
    /// パスを積むと、アプリを開いただけで OAuth のリフレッシュや SFTP の接続、WSL の起動が
    /// 走る。2 か所へ規則を写すと片方だけ緩んでも気づけないので、判定は 1 本に寄せてある。
    ///
    /// 並びは config の順（保存側が浅い順で書く）をそのまま保つ。`apply_pending_expansions`
    /// は先頭から処理するので、祖先が先に開く。
    pub fn seed_pending_tree_expansions(state: &mut WindowState) {
        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        state.ui.tree_view_state.pending_expansions = config
            .window
            .expanded_tree_nodes
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(std::path::PathBuf::from)
            .filter(|p| TreeController::is_persistable_expansion_path(p))
            .map(VirtualPath::Physical)
            .collect();
    }

    /// # Safety
    ///
    /// This function is unsafe because it calls Win32 API to initialize the window and its controls.
    pub unsafe fn initialize(
        window: HWND,
        state: &mut WindowState,
    ) -> Result<(), windows::core::Error> {
        use crate::presentation::constants::id;

        let _ = menu::create_menu(window);

        let address_bar =
            crate::presentation::components::address_bar::AddressBar::new(window, id::ADDRESS_BAR);
        let breadcrumb_bar = crate::presentation::components::breadcrumb_bar::BreadcrumbBar::new(
            window,
            id::BREADCRUMB_BAR,
        );
        let toolbar = Toolbar::new(window, id::DRIVE_BAR);
        // 登録フォルダー常設バー（#1431）。メインウィンドウの直接の子（ドロップの受け口が
        // `GetParent` から `WindowState` を引くため）。
        let folder_bar =
            crate::presentation::components::folder_bar::FolderBar::new(window, id::FOLDER_BAR);
        let status_bar = StatusBar::new(window, id::STATUS_BAR);
        let tree_view = ItemListView::new_tree(window, id::TREE_VIEW, &state.ui.theme_state.theme);
        // 上書き競合ダイアログをワーカースレッドから表示するための UI 委譲先。
        let ui_delegate = std::sync::Arc::new(
            crate::presentation::windows::job_ui_delegate::Win32JobUiDelegate::new(
                state.services.dialog_service.clone(),
                window,
            ),
        );
        let job_manager = JobManager::new_with_ui_delegate(
            state.services.file_operation_notifier.clone(),
            ui_delegate,
            state.services.list_directory_notifier.clone(),
            state.services.tree_expansion_notifier.clone(),
            state.services.role_resolved_notifier.clone(),
            state.services.sort_done_notifier.clone(),
            state.services.preview_ready_notifier.clone(),
            state.services.shortcut_resolved_notifier.clone(),
            state.services.duplicate_name_resolved_notifier.clone(),
            state.services.folder_size_notifier.clone(),
            state.services.archive_password.clone(),
        );
        // 並列実行（#1475）の初期反映。起動時の 1 回。以後の変更は `on_settings_changed` が流す。
        let startup_config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        job_manager.set_parallel_transfers(startup_config.parallel_transfers());
        // 仮想ごみ箱（#1434）の方針も同じく起動時に 1 回。以後は `on_settings_changed`。
        job_manager.set_virtual_trash(
            crate::domain::virtual_trash::VirtualTrashPolicy::from_config(
                &startup_config,
                crate::infrastructure::app_paths::virtual_trash_dir(),
                state.services.file_system.clone(),
            ),
        );
        // 永続操作ログ（#1449）の保持件数も同じく起動時に 1 回。以後は `on_settings_changed`。
        crate::infrastructure::operation_log_repository::OperationLogWriter::global()
            .set_max_entries(startup_config.operation_log_max_entries());

        if let Ok(ab) = address_bar {
            // 履歴・登録フォルダーの投入は OmnibarController に集約（#42: コマンドモード終了時の
            // 復元と同じ手順を共用する）。
            state.ui.ui_components.address_bar = Some(Box::new(ab));
            crate::presentation::windows::window_state::OmnibarController::rebuild_history_items(
                state,
            );
        }
        if let Ok(bc) = breadcrumb_bar {
            state.ui.ui_components.breadcrumb_bar = Some(bc);
        }
        // 既定モード（パンくず）に合わせて可視を確定する。COMBOBOX は WS_VISIBLE 付きで
        // 生成されるため、ここを通さないと編集欄が出たままになる（#676）。
        crate::presentation::windows::window_state::OmnibarController::apply_mode_visibility(state);

        // Initialize Panes (ListViews and TabControls)
        for (pane_idx, pane) in state.ui.pane_manager.panes.iter_mut().enumerate() {
            let lv_id = if pane_idx == 0 {
                id::LIST_VIEW
            } else {
                id::LIST_VIEW_2
            };
            let tc_id = if pane_idx == 0 {
                id::TAB_CONTROL_1
            } else {
                id::TAB_CONTROL_2
            };

            // Create ListView (オーナードロー統一ビュー) for each tab
            let active_tab_idx = pane.active_tab_index();
            for (tab_idx, tab) in pane.tabs.iter_mut().enumerate() {
                if let Ok(lv) = crate::presentation::itemviews::item_list_view::ItemListView::new(
                    window,
                    lv_id,
                    &state.ui.theme_state.theme,
                ) {
                    let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
                    // Set visibility: only active tab is visible
                    let is_active = tab_idx == active_tab_idx;
                    boxed_lv.set_visible(is_active);

                    tab.list_view = Some(boxed_lv);
                }
            }

            // ホームビュー（#681）はペインに 1 枚。生成時は非表示で、`home://` を開いている
            // 間だけ `HomeController` が一覧ビューと入れ替える。
            if let Ok(hv) = crate::presentation::components::home_view::HomeView::new(
                window,
                if pane_idx == 0 {
                    id::HOME_VIEW_1
                } else {
                    id::HOME_VIEW_2
                },
                &state.ui.theme_state.theme,
            ) {
                pane.home_view = Some(hv);
            }

            // Initialize TabControl
            if let Ok(mut tc) =
                crate::presentation::components::tab_control::TabControl::new(window, tc_id)
            {
                use crate::presentation::components::specs::TabControlOperation;
                tc.set_dpi(state.ui.theme_state.theme.dpi);
                pane.tab_control = Some(Box::new(tc));
                pane.sync_tabs();
            }
        }
        if let Ok(tb) = toolbar {
            // Populate drives directly
            if let Some(db) = tb.get_drive_bar() {
                if let Ok(drives) = state.ui.pane_manager.panes[0]
                    .active_tab()
                    .navigator
                    .list_drives()
                {
                    for d in drives {
                        db.add_drive(&d);
                    }
                }
                // Initial selection based on current path (C:\)
                db.set_cur_sel(0);
            }
            state.ui.ui_components.toolbar = Some(Box::new(tb));
        }
        match folder_bar {
            Ok(fb) => {
                state.ui.ui_components.folder_bar = Some(Box::new(fb));
                crate::presentation::windows::window_state::FolderBarController::sync(state);
            }
            Err(e) => log::warn!("フォルダーバーを作れませんでした: {e}"),
        }
        if let Ok(sb) = status_bar {
            sb.set_parts(&[-1]);
            let sb_handle = sb.get_handle();
            state.ui.ui_components.status_bar = Some(sb);
            // クラウドアイコンコンポーネントを初期化
            let dpi = state.ui.theme_state.theme.dpi;
            state.ui.ui_components.cloud_status_icons =
                crate::presentation::components::cloud_status_icons::CloudStatusIcons::create(
                    window, sb_handle, dpi,
                );
        }

        if let Ok(tv) = tree_view {
            Self::build_tree_roots(state, &tv);
            state.ui.tree_view_state.view = Some(Box::new(tv));
        }

        // 前回終了時に展開していたフォルダーノードを開き直す（#1456）。ここでは**積むだけ**で、
        // 実際に開くのは `TreeController::apply_pending_expansions`——祖先から順に、子のロード
        // 完了を待って 1 段ずつ進む必要があるため。最初の一押しは下で post する
        // `AppMessage::SyncTree` が担う。
        //
        // **積むのは `initialize` であって `build_tree_roots` ではない。** あちらは設定変更や
        // ドライブ着脱の `rebuild_tree_roots` からも呼ばれるので、そこで config から積み直すと
        // 「前回終了時の展開」が起動中に何度も蘇る。
        Self::seed_pending_tree_expansions(state);

        state.services.job_manager = Some(job_manager);

        // 初期表示は同期で組み立てる。Concurrent レーンの完了通知は
        // `notifier.set_hwnd` (main_window.rs の `CreateWindowExW` 復帰後) より前に
        // 投入すると HWND=0 で破棄されてしまうため、WM_CREATE 内のここでは
        // `list_current` で同期取得して直接描画する。以降のナビゲーションは非同期。
        //
        // 列挙に失敗したペインは `Tab::initial_listing_failed` に印が残り、HWND 確定後に
        // `NavigationController::retry_failed_initial_listings` が通常経路で開き直す（#1956）。
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            DirectoryListingController::apply_initial_listing(state, pane_index);
        }

        // 初期選択のために同期をリクエスト
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::SyncTree,
        );

        // 初期フォーカスは左ペインの**コンテンツビュー**へ。一覧を名指ししてはいけない——
        // ホーム（`home://`, #681）で起動したとき（#1472 のホームモード、または前回ホームを
        // 開いたまま終了したセッションの復元）に、隠れている一覧がフォーカスを持ち、ホームの
        // 矢印／Enter／Space が効かなくなる。行き先の判断は `focus_content_view` が持つ。
        //
        // `FocusedPane` は「ツリーか、ペインのコンテンツか」の 2 択なので、ホームでも
        // `ListView` のまま（`HVN_GOT_FOCUS` の扱いと同じ）。
        if let Some(focused) =
            crate::presentation::windows::window_state::LayoutController::focus_content_view(
                state, 0,
            )
        {
            state.ui.layout_state.last_focused_pane =
                crate::presentation::windows::window_state::FocusedPane::ListView;
            state.ui.last_focused_hwnd = Some(focused);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ConfigStore;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::temp_files::TempConfig;

    /// 積むのは**ローカルの絶対パスだけ**（#1456）。
    ///
    /// UNC（`\\wsl.localhost\<名前>` を含む）を積むと、起動しただけで 9P マウントが
    /// 起きてディストリビューションが起動する（#658）。切断中の共有なら列挙が長時間
    /// ブロックする。
    ///
    /// 保存側で絞っていても config は手で書ける。復元側にも同じ門を置かないと、アプリを
    /// 開いただけでクラウドの列挙（＝OAuth のリフレッシュ）や SFTP の接続が走る。
    /// セクション見出しの疑似ルートも同じ門で落ちる——そちらの状態は
    /// `collapsed_tree_sections` が別に持っている。
    #[test]
    fn seeding_accepts_only_local_absolute_paths() {
        let config_file = TempConfig::new();
        let repo = config_file.shared();
        let mut config = repo.load();
        config.window.expanded_tree_nodes = Some(vec![
            r"C:\work".to_string(),
            "gdrive://root/x".to_string(),
            "drives://".to_string(),
            r"\\server\share".to_string(),
            r"\\wsl.localhost\Ubuntu\home".to_string(),
            r"relative\path".to_string(),
        ]);
        repo.save(&config).expect("failed to save config");

        let mut state = create_test_state();
        state.services.config_repository = Some(repo);

        MainWindowInitializer::seed_pending_tree_expansions(&mut state);

        assert_eq!(
            state.ui.tree_view_state.pending_expansions,
            vec![VirtualPath::Physical(std::path::PathBuf::from(r"C:\work"))],
            "クラウド・セクション疑似ルート・相対パス・UNC（WSL 含む）は積まない"
        );
    }

    /// キーそのものが無い旧 config では何も積まない（#1456）。
    #[test]
    fn seeding_is_empty_without_the_config_key() {
        let config_file = TempConfig::new();
        let mut state = create_test_state();
        state.services.config_repository = Some(config_file.shared());

        MainWindowInitializer::seed_pending_tree_expansions(&mut state);

        assert!(state.ui.tree_view_state.pending_expansions.is_empty());
    }
}
