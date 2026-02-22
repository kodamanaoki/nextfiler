pub mod application;
pub mod domain;
pub mod infrastructure;
pub mod presentation;

// 以前は #[cfg(test)] が付いていましたが、
// 結合テスト (tests/*.rs) からも利用できるようにするため公開します。
pub mod test_mocks;
