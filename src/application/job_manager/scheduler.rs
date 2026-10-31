//! Key reservation for the Exclusive lane (#1475).
//!
//! A file-operation job declares the keys of the resources it touches ([`ResourceKey`]: the
//! volume / share / file system instance of its source and destination). **Jobs whose keys do not
//! intersect can run side by side**, but jobs whose keys intersect must run serially in submission
//! order (to avoid simultaneous writes to the same device, and so that a later transfer can read
//! what an earlier submitted transfer produced).
//!
//! # "Put them in the same queue" cannot express this
//!
//! The conflict relation is not transitive. A (`C:`→`D:`) and B (`D:`→`E:`) conflict, and B and
//! C (`E:`→`F:`) conflict too, but A and C can run at the same time. If each job is assigned to
//! one queue, wherever B is placed either the serialization of one side breaks or A and C are
//! needlessly serialized as well. So it is solved by **key reservation**: there is only one
//! waiting queue, and scanning from the head it wakes every job that "intersects neither the
//! held keys nor the keys of the jobs waiting ahead of it".
//!
//! # No overtaking (preventing starvation)
//!
//! The keys of a job that cannot start yet are shown to the jobs behind it as **reserved**.
//! Without this, a small job on the same key could keep overtaking a large transfer that waits for
//! a congested key, indefinitely. A job that does not intersect a reservation can pass, so the
//! intended parallelism is not lost. As a result **the order per key is the submission order**,
//! and two jobs whose completion order differs from their submission order never have
//! intersecting keys (i.e. they are independent of each other). This property is why the Undo
//! history can keep stacking in completion order (#541).
//!
//! # Comparison ignores case and is not a `HashMap` key
//!
//! `\\SERVER\Share` and `\\server\share` are the same share, and `WNetGetUniversalNameW` has no
//! contract to normalize even the case of the spelling. The comparison is delegated to
//! [`same_wide`] (`CompareStringOrdinal(.., TRUE)`), and no separate case-folded canonical form is
//! defined — that would only add the thing to verify, namely whether that canonical form agrees
//! with `CompareStringOrdinal`. The held keys number only as many as the concurrently running
//! jobs, so they are compared linearly.

use crate::domain::file_system::ResourceKey;
use crate::infrastructure::path_identity::same_wide;

/// Whether two keys conflict (point at the same resource). [`ResourceKey::All`] conflicts with
/// everything.
pub(super) fn conflicts(a: &ResourceKey, b: &ResourceKey) -> bool {
    match (a, b) {
        (ResourceKey::All, _) | (_, ResourceKey::All) => true,
        (ResourceKey::Volume(x), ResourceKey::Volume(y)) => same_wide(x, y),
        (ResourceKey::Share(x), ResourceKey::Share(y)) => same_wide(x, y),
        (ResourceKey::Instance(x), ResourceKey::Instance(y)) => x == y,
        _ => false,
    }
}

/// Returns, in ascending order, the indices of the jobs in the waiting queue (in submission order)
/// that can start now.
///
/// `held` is the keys held by running jobs. Scanning the queue from the head, it selects only the
/// jobs that intersect neither the held keys nor **the keys of the jobs ahead of them** (no
/// overtaking).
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
        // Whether it starts or waits, to the jobs behind it these are the same "taken keys".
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

    /// `All` blocks everything, whether it is held or in the waiting queue, in both directions.
    #[test]
    fn all_conflicts_with_everything_both_ways() {
        let held = vec![vec![ResourceKey::All]];
        assert_eq!(run(&[vec![volume("C")]], &held), Vec::<usize>::new());

        let held = vec![vec![volume("C")]];
        assert_eq!(run(&[vec![ResourceKey::All]], &held), Vec::<usize>::new());

        // If nothing is running, `All` can run too, but everything behind it is blocked.
        let queue = vec![vec![ResourceKey::All], vec![volume("Z")]];
        assert_eq!(run(&queue, &[]), vec![0]);
    }

    /// A / B / C of the design document. While A (C→D) is running, B (D→E) waits, and C (E→F)
    /// cannot overtake the E that B reserved. X→Y, which does not intersect B, passes.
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

    /// Aliases that differ only in the case of the spelling are the same key (the comparison rule
    /// of #1475).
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

    /// Different kinds are different resources even when the spelling is the same.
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
