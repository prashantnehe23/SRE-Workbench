//! The SLI ratio: good events over valid events (R6). The only place the division is written.

/// `good / valid`, or `None` when there are no valid events (there is nothing to measure, which
/// is not the same as 0% or 100%). `good` cannot exceed `valid`; if it does the ratio is capped
/// at 1 rather than reporting more than all.
pub fn sli_ratio(good: u64, valid: u64) -> Option<f64> {
    if valid == 0 {
        None
    } else {
        Some((good.min(valid)) as f64 / valid as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_divides_good_by_valid_and_says_nothing_when_nothing_was_valid() {
        assert_eq!(sli_ratio(720, 1000), Some(0.72));
        assert_eq!(sli_ratio(0, 5), Some(0.0));
        assert_eq!(sli_ratio(5, 5), Some(1.0));
        assert_eq!(sli_ratio(0, 0), None);
        assert_eq!(sli_ratio(7, 5), Some(1.0), "never more than all");
    }
}
