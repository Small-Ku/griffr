//! Shared launcher chrome metrics. Native hit testing and Freya draw the same
//! caption-bounds contract in logical pixels.
/// Outer transparent shadow margins matching original native shadow geometry
/// (16px top/left/right, 18px bottom; collapsed to 0 when maximized).
pub(super) const SHADOW_TOP: f32 = 16.;
pub(super) const SHADOW_RIGHT: f32 = 16.;
pub(super) const SHADOW_BOTTOM: f32 = 18.;
pub(super) const SHADOW_LEFT: f32 = 16.;
/// Official root: rounded-3xl shell, 12 padding, 8 gap, 18 stage radius.
pub(super) const ROOT_PAD: f32 = 12.;
pub(super) const ROOT_GAP: f32 = 8.;
pub(super) const ROOT_RADIUS: f32 = 24.;
pub(super) const STAGE_RADIUS: f32 = 18.;
/// Header inset from the outer shell edge (12 shell padding + 16 stage inset).
pub(super) const INSET: f32 = 28.;
pub(super) const CAPTION_SIZE: f32 = 40.;
pub(super) const CAPTION_GAP: f32 = 12.;

#[cfg(any(target_os = "windows", test))]
pub(super) fn maximize_contains(client_width: f32, x: f32, y: f32, maximized: bool) -> bool {
    let top = if maximized { INSET } else { SHADOW_TOP + INSET };
    let right_inset = if maximized {
        INSET
    } else {
        SHADOW_RIGHT + INSET
    };
    // Maximize/restore is second from the right, immediately before Close.
    let right = client_width - right_inset - CAPTION_SIZE - CAPTION_GAP;
    (right - CAPTION_SIZE..right).contains(&x) && (top..top + CAPTION_SIZE).contains(&y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maximize_bounds_are_disjoint_from_neighbor_buttons() {
        let width = 1164.;
        // Close: [1096, 1136), gap: 12, Maximize: [1044, 1084), gap: 12, Minimize: [992, 1032)
        assert!(maximize_contains(width, 1064., 48., true));
        assert!(maximize_contains(width, 1044., 28., true));
        assert!(!maximize_contains(width, 1043., 28., true));
        assert!(!maximize_contains(width, 1084., 48., true)); // right edge
        assert!(!maximize_contains(width, 1012., 48., true)); // minimize
        assert!(!maximize_contains(width, 1116., 48., true)); // close
        assert!(!maximize_contains(width, 1064., 68., true)); // below
                                                              // 820 -> close: [752, 792), max: [700, 740)
        assert!(maximize_contains(820., 720., 48., true));
        // Non-maximized window includes outer shadow margins around the shell.
        let win_w = width + SHADOW_LEFT + SHADOW_RIGHT;
        assert!(maximize_contains(
            win_w,
            SHADOW_LEFT + 1064.,
            SHADOW_TOP + 48.,
            false
        ));
        // The outer client includes the transparent shadow margins, so the
        // non-maximized button is shifted by SHADOW_LEFT and SHADOW_TOP:
        // Close [1112, 1152), Maximize [1060, 1100), Minimize [1008, 1048).
        // The old shell-relative point (1064, 48) is inside the real button.
        assert!(maximize_contains(win_w, 1064., 48., false));
        assert!(!maximize_contains(win_w, 1059., 48., false)); // left edge/shell gap
        assert!(!maximize_contains(win_w, 1100., 48., false)); // right edge
        assert!(!maximize_contains(win_w, 1064., 43., false)); // above
        assert!(!maximize_contains(win_w, 1028., 48., false)); // minimize
        assert!(!maximize_contains(win_w, 1132., 48., false)); // close
    }
}
