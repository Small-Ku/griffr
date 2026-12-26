//! Shared launcher chrome metrics. Native hit testing and Freya draw the same
//! caption-bounds contract in logical pixels.
pub(super) const INSET: f32 = 16.;
pub(super) const CAPTION_SIZE: f32 = 40.;
pub(super) const CAPTION_GAP: f32 = 12.;

#[cfg(any(target_os = "windows", test))]
pub(super) fn maximize_contains(client_width: f32, x: f32, y: f32) -> bool {
    // Maximize/restore is second from the right, immediately before Close.
    let right = client_width - INSET - CAPTION_SIZE - CAPTION_GAP;
    (right - CAPTION_SIZE..right).contains(&x) && (INSET..INSET + CAPTION_SIZE).contains(&y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maximize_bounds_are_disjoint_from_neighbor_buttons() {
        let width = 1164.;
        // Close: [1108, 1148), gap: 12, Maximize: [1056, 1096), gap: 12, Minimize: [1004, 1044)
        assert!(maximize_contains(width, 1076., 36.));
        assert!(maximize_contains(width, 1056., 16.));
        assert!(!maximize_contains(width, 1055., 16.));
        assert!(!maximize_contains(width, 1096., 36.)); // right edge
        assert!(!maximize_contains(width, 1024., 36.)); // minimize
        assert!(!maximize_contains(width, 1128., 36.)); // close
        assert!(!maximize_contains(width, 1076., 56.)); // below
                                                        // 820 -> close: [764, 804), max: [712, 752)
        assert!(maximize_contains(820., 732., 36.));
    }
}
