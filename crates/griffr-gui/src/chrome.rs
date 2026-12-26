//! Shared launcher chrome metrics. Native hit testing and Freya draw the same
//! caption-bounds contract in logical pixels.
/// Official root: transparent rounded-3xl shell, 12 padding, 8 gap, 18 stage radius.
pub(super) const ROOT_PAD: f32 = 12.;
pub(super) const ROOT_GAP: f32 = 8.;
pub(super) const ROOT_RADIUS: f32 = 24.;
pub(super) const STAGE_RADIUS: f32 = 18.;
/// Header inset from the outer window edge (12 shell padding + 16 stage inset).
pub(super) const INSET: f32 = 28.;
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
        // Close: [1096, 1136), gap: 12, Maximize: [1044, 1084), gap: 12, Minimize: [992, 1032)
        assert!(maximize_contains(width, 1064., 48.));
        assert!(maximize_contains(width, 1044., 28.));
        assert!(!maximize_contains(width, 1043., 28.));
        assert!(!maximize_contains(width, 1084., 48.)); // right edge
        assert!(!maximize_contains(width, 1012., 48.)); // minimize
        assert!(!maximize_contains(width, 1116., 48.)); // close
        assert!(!maximize_contains(width, 1064., 68.)); // below
                                                        // 820 -> close: [752, 792), max: [700, 740)
        assert!(maximize_contains(820., 720., 48.));
    }
}
