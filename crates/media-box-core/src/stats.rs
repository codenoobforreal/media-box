//! 轻量统计工具。

/// 求中位数：先剔除非有限值（NaN / ±∞），再用 `total_cmp` 排序。
///
/// 非有限值不能参与统计：NaN 虽能被 `total_cmp` 排到末尾，但偶数长度时
/// `f64::midpoint(finite, NaN)` 仍返回 NaN，会把污染扩散到 VMAF / YDIF 汇总。
/// 全部输入都非有限时返回 `None`。
///
/// # Panics
///
/// 不会 panic：`mid` 由已判空的长度推出，索引都在界内。
pub fn f64_median(v: &mut [f64]) -> Option<f64> {
    // 原地筛选：把有限值交换到前缀，保留本函数就地重排输入的既有行为，
    // 且不为每次调用分配新缓冲。
    let mut kept = 0;
    for read in 0..v.len() {
        if v[read].is_finite() {
            v.swap(kept, read);
            kept += 1;
        }
    }
    let finite = &mut v[..kept];
    let n = finite.len();

    if n == 0 {
        return None;
    }

    let mid = n / 2;
    finite.select_nth_unstable_by(mid, f64::total_cmp);

    if n % 2 == 1 {
        Some(finite[mid])
    } else {
        let lower = *finite[..mid]
            .iter()
            .max_by(|a, b| a.total_cmp(b))
            .expect("切片非空时 max_by 必有结果");
        Some(f64::midpoint(lower, finite[mid]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn medians_odd_even_empty_and_unsorted() {
        assert_eq!(f64_median(&mut []), None);
        assert_eq!(f64_median(&mut [3.0]), Some(3.0));

        // 乱序奇数个：取正中位
        assert_eq!(f64_median(&mut [3.0, 1.0, 2.0]), Some(2.0));
        // 偶数个：取中间两数平均
        assert_eq!(f64_median(&mut [4.0, 1.0, 3.0, 2.0]), Some(2.5));
        // 全等不受分区影响
        assert_eq!(f64_median(&mut [5.0, 5.0, 5.0]), Some(5.0));
    }

    #[test]
    fn non_finite_values_are_filtered_before_median() {
        // 奇数长度：过滤 NaN 后剩 [1, 3]，取中点 2.0（而不是 NaN 或 3.0）。
        assert_eq!(f64_median(&mut [1.0, f64::NAN, 3.0]), Some(2.0));
        // 偶数长度：过去 lower 取到 NaN 会让 midpoint 输出 NaN，现在只返回剩余值。
        assert_eq!(f64_median(&mut [f64::NAN, 1.0]), Some(1.0));
        assert_eq!(f64_median(&mut [1.0, 2.0, f64::NAN, 3.0]), Some(2.0));
        // ±∞ 同样剔除。
        assert_eq!(
            f64_median(&mut [f64::INFINITY, 2.0, f64::NEG_INFINITY, 4.0]),
            Some(3.0)
        );
        // 全部非有限时没有可用样本。
        assert_eq!(f64_median(&mut [f64::NAN, f64::INFINITY]), None);
    }
}
