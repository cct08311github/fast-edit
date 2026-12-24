//! Numbers about time: what a measurement reports, and (for the window) how long
//! something waits.

/// The middle value; of an even number, the higher of the two in the middle.
pub fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_slow_run_in_three_does_not_decide_but_two_do() {
        assert_eq!(median(vec![1053.0, 712.0, 300.0]), 712.0);
        assert_eq!(median(vec![1053.0, 1100.0, 300.0]), 1053.0);
        assert_eq!(median(vec![1.0, 2.0]), 2.0);
        assert_eq!(median(vec![]), 0.0);
    }
}
