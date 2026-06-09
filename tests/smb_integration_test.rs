#[cfg(target_os = "windows")]
mod smb_integration {
    use nextfiler::domain::file_system::{FileItem, FileSystem, FileType, collect_directory};
    use nextfiler::infrastructure::smb_filesystem::SmbConnectionManager;
    use nextfiler::tests::mocks::MockFileSystem;
    use std::io::{Read, Write};
    use std::path::PathBuf;

    /// UNCパスをキーにした MockFileSystem の directory_listing から
    /// ファイル一覧が正しく取得できることを検証する。
    #[test]
    fn test_smb_list_directory() {
        let mock = MockFileSystem::new(vec![]);
        let share_path = PathBuf::from(r"\\server\share");

        let items = vec![
            FileItem::new(
                "doc.txt".to_string(),
                share_path.join("doc.txt"),
                FileType::File,
                1024,
                None,
                0,
            ),
            FileItem::new(
                "subdir".to_string(),
                share_path.join("subdir"),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ];
        mock.set_directory_listing(share_path.clone(), items);

        let result = collect_directory(&mock, &share_path).unwrap();
        assert_eq!(result.len(), 2);
        assert!(result.iter().any(|i| i.name == "doc.txt"));
        assert!(result.iter().any(|i| i.name == "subdir"));
    }

    /// UNCパス上のファイルを open_read で読み込み、
    /// ローカルパスへ open_write でコピーできることを検証する。
    #[test]
    fn test_smb_copy_file() {
        let mock = MockFileSystem::new(vec![]);
        let src = PathBuf::from(r"\\server\share\file.txt");
        let dst = PathBuf::from(r"C:\local\file.txt");
        let content = b"Hello, SMB!";

        mock.set_read_data(src.clone(), content.to_vec());

        let mut reader = mock.open_read(&src).unwrap();
        let mut data = Vec::new();
        reader.read_to_end(&mut data).unwrap();

        let writable = mock.as_writable().unwrap();
        let mut writer = writable.open_write(&dst, None, None, None).unwrap();
        writer.write_all(&data).unwrap();
        writer.flush().unwrap();

        assert_eq!(mock.get_write_data(&dst).unwrap(), content);
    }

    /// 資格情報が保存されていない共有への再接続試行は
    /// Win32 呼び出しなしに Ok(false) を返すことを検証する。
    #[test]
    fn test_smb_reconnect_no_credentials_returns_false() {
        let result = SmbConnectionManager::try_reconnect("nonexistent-server", "nonexistent-share");
        assert!(matches!(result, Ok(false)));
    }
}
