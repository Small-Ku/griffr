//! Shared launcher chrome metrics. Native hit testing and Freya draw the same
//! caption-bounds contract in logical pixels.
pub(super) const INSET: f32 = 14.;
pub(super) const CAPTION_SIZE: f32 = 38.;
pub(super) const CAPTION_GAP: f32 = 7.;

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
        assert!(maximize_contains(width, 1070., 33.));
        assert!(maximize_contains(width, 1067., 14.));
        assert!(!maximize_contains(width, 1066., 14.));
        assert!(!maximize_contains(width, 1105., 33.)); // right edge
        assert!(!maximize_contains(width, 1025., 33.)); // minimize
        assert!(!maximize_contains(width, 1131., 33.)); // close
        assert!(!maximize_contains(width, 1070., 52.)); // below
        assert!(maximize_contains(820., 726., 33.));
    }
}
