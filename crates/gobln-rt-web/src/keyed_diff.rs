//! Zero-dependency keyed list diff planner using prefix/suffix trimming and $O(n \log n)$ LIS.

use std::collections::BTreeMap;

/// Minimal DOM mutation operation produced by [`plan_keyed_diff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffOp {
    /// Keep existing node at `old_index` in place (no DOM move needed).
    Keep { old_index: usize, new_index: usize },
    /// Insert a new node for `key` before `before_key` (or append when `None`).
    Insert {
        new_index: usize,
        key: String,
        before_key: Option<String>,
    },
    /// Move existing node from `old_index` before `before_key` (or append when `None`).
    Move {
        old_index: usize,
        new_index: usize,
        before_key: Option<String>,
    },
    /// Remove existing node at `old_index`.
    Remove { old_index: usize, key: String },
}

/// Computes a minimal mutation plan transforming `old_keys` into `new_keys`.
///
/// Keys within each slice are assumed distinct. Uses common prefix/suffix trimming
/// followed by Longest Increasing Subsequence (LIS) over surviving middle nodes so
/// the largest already-ordered run stays unmoved.
pub fn plan_keyed_diff(old_keys: &[&str], new_keys: &[&str]) -> Vec<DiffOp> {
    let mut ops = Vec::new();
    let mut start = 0usize;
    let mut old_end = old_keys.len();
    let mut new_end = new_keys.len();

    // 1. Trim common prefix.
    while start < old_end && start < new_end && old_keys[start] == new_keys[start] {
        ops.push(DiffOp::Keep {
            old_index: start,
            new_index: start,
        });
        start += 1;
    }

    // 2. Trim common suffix.
    let mut suffix_keeps = Vec::new();
    while old_end > start && new_end > start && old_keys[old_end - 1] == new_keys[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
        suffix_keeps.push(DiffOp::Keep {
            old_index: old_end,
            new_index: new_end,
        });
    }
    suffix_keeps.reverse();

    // 3. Fast paths for empty middle slices.
    if start == old_end {
        for new_idx in (start..new_end).rev() {
            let before_key = new_keys.get(new_idx + 1).map(|s| (*s).to_string());
            ops.push(DiffOp::Insert {
                new_index: new_idx,
                key: new_keys[new_idx].to_string(),
                before_key,
            });
        }
        ops.extend(suffix_keeps);
        return ops;
    }
    if start == new_end {
        for (old_idx, key) in old_keys.iter().enumerate().take(old_end).skip(start) {
            ops.push(DiffOp::Remove {
                old_index: old_idx,
                key: (*key).to_string(),
            });
        }
        ops.extend(suffix_keeps);
        return ops;
    }

    // 4. General middle case: deterministic map from new_key -> middle position.
    let new_mid_len = new_end - start;
    let mut new_pos_by_key: BTreeMap<&str, usize> = BTreeMap::new();
    for (mid_idx, key) in new_keys[start..new_end].iter().enumerate() {
        new_pos_by_key.insert(*key, mid_idx);
    }

    let mut new_to_old: Vec<Option<usize>> = vec![None; new_mid_len];
    for (old_idx, key) in old_keys.iter().enumerate().take(old_end).skip(start) {
        if let Some(&new_mid_idx) = new_pos_by_key.get(*key) {
            new_to_old[new_mid_idx] = Some(old_idx);
        } else {
            ops.push(DiffOp::Remove {
                old_index: old_idx,
                key: (*key).to_string(),
            });
        }
    }

    // Compute LIS over indices of `new_to_old` whose values are `Some(old_index)`.
    let lis_mask = compute_lis_mask(&new_to_old);

    // Walk remaining `new_keys` backwards so `before_key` is always already placed.
    for mid_idx in (0..new_mid_len).rev() {
        let new_idx = start + mid_idx;
        let before_key = new_keys.get(new_idx + 1).map(|s| (*s).to_string());
        match new_to_old[mid_idx] {
            None => ops.push(DiffOp::Insert {
                new_index: new_idx,
                key: new_keys[new_idx].to_string(),
                before_key,
            }),
            Some(old_index) => {
                if lis_mask[mid_idx] {
                    ops.push(DiffOp::Keep {
                        old_index,
                        new_index: new_idx,
                    });
                } else {
                    ops.push(DiffOp::Move {
                        old_index,
                        new_index: new_idx,
                        before_key,
                    });
                }
            }
        }
    }

    ops.extend(suffix_keeps);
    ops
}

/// Returns a boolean mask over `new_to_old` marking elements belonging to a
/// Longest Increasing Subsequence of `Some(old_index)` entries in $O(n \log n)$.
fn compute_lis_mask(new_to_old: &[Option<usize>]) -> Vec<bool> {
    let mut mask = vec![false; new_to_old.len()];
    // `tails[len]` stores the index in `new_to_old` of the smallest `old_index`
    // ending an increasing subsequence of length `len + 1`.
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; new_to_old.len()];

    for (i, slot) in new_to_old.iter().enumerate() {
        let Some(old_idx) = *slot else {
            continue;
        };
        let pos = tails.partition_point(|&ti| new_to_old[ti].unwrap() < old_idx);
        if pos > 0 {
            prev[i] = Some(tails[pos - 1]);
        }
        if pos == tails.len() {
            tails.push(i);
        } else {
            tails[pos] = i;
        }
    }

    let mut cur = tails.last().copied();
    while let Some(idx) = cur {
        mask[idx] = true;
        cur = prev[idx];
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulates applying a [`DiffOp`] plan to `old_keys` and returns the resulting key order.
    fn apply_ops(old_keys: &[&str], ops: &[DiffOp]) -> Vec<String> {
        let mut nodes: Vec<(Option<usize>, String)> = old_keys
            .iter()
            .enumerate()
            .map(|(i, k)| (Some(i), (*k).to_string()))
            .collect();

        for op in ops {
            match op {
                DiffOp::Keep { .. } => {}
                DiffOp::Remove { old_index, key } => {
                    let pos = nodes
                        .iter()
                        .position(|(orig, k)| *orig == Some(*old_index) && k == key)
                        .unwrap_or_else(|| panic!("missing node to remove: {old_index}:{key}"));
                    nodes.remove(pos);
                }
                DiffOp::Insert {
                    key, before_key, ..
                } => {
                    let insert_at = match before_key {
                        Some(bk) => nodes
                            .iter()
                            .position(|(_, k)| k == bk)
                            .unwrap_or_else(|| panic!("missing anchor `{bk}` for insert `{key}`")),
                        None => nodes.len(),
                    };
                    nodes.insert(insert_at, (None, key.clone()));
                }
                DiffOp::Move {
                    old_index,
                    before_key,
                    ..
                } => {
                    let from = nodes
                        .iter()
                        .position(|(orig, _)| *orig == Some(*old_index))
                        .unwrap_or_else(|| panic!("missing node to move: old_index={old_index}"));
                    let item = nodes.remove(from);
                    let to = match before_key {
                        Some(bk) => nodes
                            .iter()
                            .position(|(_, k)| k == bk)
                            .unwrap_or_else(|| panic!("missing anchor `{bk}` for move")),
                        None => nodes.len(),
                    };
                    nodes.insert(to, item);
                }
            }
        }

        nodes.into_iter().map(|(_, k)| k).collect()
    }

    fn count_ops(ops: &[DiffOp]) -> (usize, usize, usize, usize) {
        let (mut keep, mut ins, mut mov, mut rem) = (0, 0, 0, 0);
        for op in ops {
            match op {
                DiffOp::Keep { .. } => keep += 1,
                DiffOp::Insert { .. } => ins += 1,
                DiffOp::Move { .. } => mov += 1,
                DiffOp::Remove { .. } => rem += 1,
            }
        }
        (keep, ins, mov, rem)
    }

    fn assert_plan(old_keys: &[&str], new_keys: &[&str]) -> Vec<DiffOp> {
        let ops = plan_keyed_diff(old_keys, new_keys);
        let applied = apply_ops(old_keys, &ops);
        let expected: Vec<String> = new_keys.iter().map(|s| (*s).to_string()).collect();
        assert_eq!(applied, expected, "ops={ops:?}");
        ops
    }

    #[test]
    fn empty_and_identical_lists_require_zero_mutations() {
        let empty = assert_plan(&[], &[]);
        assert_eq!(count_ops(&empty), (0, 0, 0, 0));

        let same = assert_plan(&["a", "b", "c"], &["a", "b", "c"]);
        assert_eq!(count_ops(&same), (3, 0, 0, 0));
    }

    #[test]
    fn pure_inserts_and_removes() {
        let ins_all = assert_plan(&[], &["a", "b"]);
        assert_eq!(count_ops(&ins_all), (0, 2, 0, 0));

        let rem_all = assert_plan(&["a", "b"], &[]);
        assert_eq!(count_ops(&rem_all), (0, 0, 0, 2));

        let ins_prefix = assert_plan(&["b", "c"], &["a", "b", "c"]);
        assert_eq!(count_ops(&ins_prefix), (2, 1, 0, 0));

        let ins_suffix = assert_plan(&["a", "b"], &["a", "b", "c"]);
        assert_eq!(count_ops(&ins_suffix), (2, 1, 0, 0));

        let ins_mid = assert_plan(&["a", "c"], &["a", "b", "c"]);
        assert_eq!(count_ops(&ins_mid), (2, 1, 0, 0));
    }

    #[test]
    fn ten_element_swap_produces_minimal_moves() {
        let old = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
        let new = ["0", "8", "2", "3", "4", "5", "6", "7", "1", "9"];
        let ops = assert_plan(&old, &new);
        assert_eq!(count_ops(&ops), (8, 0, 2, 0), "ops={ops:?}");
    }

    #[test]
    fn full_reversal_keeps_single_element_and_moves_rest() {
        let ops = assert_plan(&["a", "b", "c", "d"], &["d", "c", "b", "a"]);
        assert_eq!(count_ops(&ops), (1, 0, 3, 0), "ops={ops:?}");
    }

    #[test]
    fn combined_remove_insert_and_reorder() {
        let ops = assert_plan(&["a", "b", "c", "d", "e"], &["a", "d", "b", "c", "f"]);
        assert_eq!(count_ops(&ops), (3, 1, 1, 1), "ops={ops:?}");
        assert!(ops.iter().any(|op| matches!(op, DiffOp::Remove { key, .. } if key == "e")));
        assert!(ops.iter().any(|op| matches!(op, DiffOp::Insert { key, .. } if key == "f")));
        assert!(ops.iter().any(|op| matches!(op, DiffOp::Move { old_index: 3, .. })));
    }

    #[test]
    fn large_thousand_row_reorder_and_swap_matches_target() {
        let owned: Vec<String> = (0..1000).map(|i| format!("row-{i}")).collect();
        let old: Vec<&str> = owned.iter().map(String::as_str).collect();
        let mut new = old.clone();
        new.swap(1, 998);
        let ops = assert_plan(&old, &new);
        assert_eq!(count_ops(&ops), (998, 0, 2, 0));

        let mut rotated = old.clone();
        rotated.rotate_left(137);
        let ops_rot = assert_plan(&old, &rotated);
        assert_eq!(count_ops(&ops_rot), (863, 0, 137, 0));
    }
}
