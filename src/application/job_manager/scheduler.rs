//! Exclusive レーンのキー予約（#1475）。
//!
//! ファイル操作のジョブは、自分が触る資源のキー（[`ResourceKey`]。送信元・宛先のボリューム /
//! 共有 / FS インスタンス）を宣言する。**キーが交わらないジョブどうしは並走できる**が、
//! 交わるジョブは投入順に直列でなければならない（同じデバイスへの同時書き込みを避ける・
//! 先に投入した転送の生成物を後の転送が読む）。
//!
//! # 「同じキューへ入れる」では表せない
//!
//! 競合関係は推移的でない。A（`C:`→`D:`）と B（`D:`→`E:`）は競合し、B と C（`E:`→`F:`）も
//! 競合するが、A と C は同時に走れる。ジョブを 1 つのキューへ割り当てる形では、B をどちらへ
//! 置いても片方の直列性が壊れるか、A と C まで不要に直列化される。よって**キーの予約**で解く:
//! 待ち行列は 1 本だけ持ち、先頭から見て「保持中のキーとも、自分より前で待っているジョブの
//! キーとも交わらない」ジョブを起こす。
//!
//! # 追い越し禁止（飢餓の防止）
//!
//! 走り出せないジョブのキーは**予約済み**として後続にも見せる。こうしないと、混雑したキーを
//! 待つ大きな転送の脇を、同じキーへの小さなジョブが延々と追い越し続けられる。予約と交わらない
//! ジョブは通れるので、目的の並列化は失われない。結果として**キーごとの順序は投入順**に保たれ、
//! 完了順が投入順と入れ替わる 2 本は必ずキーが交わらない（＝互いに独立）。Undo の履歴が完了順に
//! 積む（#541）ままで済むのはこの性質による。
//!
//! # 比較は大小無視・`HashMap` の鍵にしない
//!
//! `\\SERVER\Share` と `\\server\share` は同じ共有で、`WNetGetUniversalNameW` は綴りの大小まで
//! 正規化する契約を持たない。比較は [`same_wide`]（`CompareStringOrdinal(.., TRUE)`）に委ね、
//! 大小を畳んだ正規形を別に定義しない——その正規形が `CompareStringOrdinal` と一致するかという
//! 検証対象が増えるだけである。保持中のキーは同時実行ジョブの数だけしか無いので、線形に比べる。

use crate::domain::file_system::ResourceKey;
use crate::infrastructure::path_identity::same_wide;

/// 2 つのキーが競合するか（同じ資源を指すか）。[`ResourceKey::All`] は何とでも競合する。
pub(super) fn conflicts(a: &ResourceKey, b: &ResourceKey) -> bool {
    match (a, b) {
        (ResourceKey::All, _) | (_, ResourceKey::All) => true,
        (ResourceKey::Volume(x), ResourceKey::Volume(y)) => same_wide(x, y),
        (ResourceKey::Share(x), ResourceKey::Share(y)) => same_wide(x, y),
        (ResourceKey::Instance(x), ResourceKey::Instance(y)) => x == y,
        _ => false,
    }
}

/// 待ち行列（投入順）のうち、いま走り出せるジョブの添字を昇順で返す。
///
/// `held` は実行中ジョブが保持しているキー。待ち行列を先頭から見て、保持中のキーとも
/// **自分より前のジョブのキー**とも交わらないものだけを選ぶ（追い越し禁止）。
pub(super) fn runnable(queue: &[&[ResourceKey]], held: &[&[ResourceKey]]) -> Vec<usize> {
    let mut reserved: Vec<&ResourceKey> = held.iter().flat_map(|keys| keys.iter()).collect();
    let mut out = Vec::new();
    for (index, keys) in queue.iter().enumerate() {
        let blocked = keys
            .iter()
            .any(|key| reserved.iter().any(|taken| conflicts(key, taken)));
        if !blocked {
            out.push(index);
        }
        // 走り出しても待っても、後続から見れば同じ「取られたキー」。
        reserved.extend(keys.iter());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(text: &str) -> ResourceKey {
        ResourceKey::Volume(text.encode_utf16().collect())
    }

    fn share(text: &str) -> ResourceKey {
        ResourceKey::Share(text.encode_utf16().collect())
    }

    fn run(queue: &[Vec<ResourceKey>], held: &[Vec<ResourceKey>]) -> Vec<usize> {
        let queue: Vec<&[ResourceKey]> = queue.iter().map(Vec::as_slice).collect();
        let held: Vec<&[ResourceKey]> = held.iter().map(Vec::as_slice).collect();
        runnable(&queue, &held)
    }

    #[test]
    fn disjoint_keys_run_together() {
        let queue = vec![
            vec![volume("C"), volume("D")],
            vec![volume("E"), volume("F")],
        ];
        assert_eq!(run(&queue, &[]), vec![0, 1]);
    }

    #[test]
    fn overlapping_key_waits() {
        let held = vec![vec![volume("C"), volume("D")]];
        let queue = vec![vec![volume("D"), volume("E")], vec![volume("X")]];
        assert_eq!(run(&queue, &held), vec![1]);
    }

    /// `All` は保持中でも待ち行列でも、どちら向きにも全部を止める。
    #[test]
    fn all_conflicts_with_everything_both_ways() {
        let held = vec![vec![ResourceKey::All]];
        assert_eq!(run(&[vec![volume("C")]], &held), Vec::<usize>::new());

        let held = vec![vec![volume("C")]];
        assert_eq!(run(&[vec![ResourceKey::All]], &held), Vec::<usize>::new());

        // 何も走っていなければ `All` も走れるが、その後ろは全部止まる。
        let queue = vec![vec![ResourceKey::All], vec![volume("Z")]];
        assert_eq!(run(&queue, &[]), vec![0]);
    }

    /// 設計文書の A / B / C。A（C→D）が走っている間、B（D→E）は待ち、C（E→F）は B の
    /// 予約した E を追い越せない。B と交わらない X→Y は通る。
    #[test]
    fn a_blocked_job_reserves_its_keys_against_overtaking() {
        let held = vec![vec![volume("C"), volume("D")]];
        let queue = vec![
            vec![volume("D"), volume("E")],
            vec![volume("E"), volume("F")],
            vec![volume("X"), volume("Y")],
        ];
        assert_eq!(run(&queue, &held), vec![2]);
    }

    /// 綴りの大小だけが違う別名は同じキー（#1475 の比較規則）。
    #[test]
    fn case_only_alias_keys_conflict() {
        assert!(conflicts(
            &share(r"\\SERVER\Share"),
            &share(r"\\server\share")
        ));
        assert!(conflicts(
            &volume(r"\\?\Volume{ABC}\"),
            &volume(r"\\?\volume{abc}\")
        ));
        assert!(!conflicts(&share(r"\\server\a"), &share(r"\\server\b")));
    }

    /// 種類が違えば綴りが同じでも別の資源。
    #[test]
    fn different_kinds_never_conflict() {
        assert!(!conflicts(&volume("x"), &share("x")));
        assert!(!conflicts(
            &ResourceKey::Instance(1),
            &ResourceKey::Instance(2)
        ));
        assert!(conflicts(
            &ResourceKey::Instance(7),
            &ResourceKey::Instance(7)
        ));
        assert!(!conflicts(&ResourceKey::Instance(7), &volume("7")));
    }
}
