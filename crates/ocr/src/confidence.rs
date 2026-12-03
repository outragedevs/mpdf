//! Confidence: the batch rule ([`low_confidence`]), a threshold with its own range check.

/// The batch rule: a word is flagged when `0 <= conf <= threshold` (default 60). Negative or
/// above-threshold values are not flagged; NaN is not.
pub fn low_confidence(confidence: f32, threshold: f32) -> bool {
    (0.0..=threshold).contains(&confidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything in `0..=threshold` flags, and negatives never do.
    #[test]
    fn batch_threshold_flags_its_range() {
        assert!(low_confidence(60.0, 60.0), "at the threshold it flags");
        assert!(low_confidence(0.0, 60.0));
        assert!(!low_confidence(60.5, 60.0));
        assert!(!low_confidence(-1.0, 60.0), "negative confidences are out of the rule's range");
        assert!(!low_confidence(f32::NAN, 60.0));
        assert!(!low_confidence(65.0, 60.0));
    }
}
