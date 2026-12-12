use super::*;

fn make_size(cols: u16, rows: u16) -> TerminalSize {
    TerminalSize { cols, rows }
}

#[test]
fn test_banner_tiers_and_heights() {
    // Hero: cols >= 68 and rows >= 16 → 8 rows
    assert_eq!(banner_height(make_size(80, 24)), 8);
    assert_eq!(banner_height(make_size(68, 16)), 8);
    assert_eq!(banner_height(make_size(120, 30)), 8);

    // Medium: cols >= 44 (but not hero) → 5 rows
    assert_eq!(banner_height(make_size(55, 24)), 5);
    assert_eq!(banner_height(make_size(80, 12)), 5); // rows < 16, so not hero
    assert_eq!(banner_height(make_size(44, 24)), 5);
    assert_eq!(banner_height(make_size(67, 24)), 5); // cols < 68, so not hero

    // Compact: everything else → 3 rows
    assert_eq!(banner_height(make_size(30, 24)), 3);
    assert_eq!(banner_height(make_size(24, 24)), 3);
    assert_eq!(banner_height(make_size(43, 24)), 3);
}

#[test]
fn test_all_frames_and_widths_strict_alignment() {
    let widths = [24, 30, 44, 60, 68, 80, 120];
    let title = "HyperCode — Provider-Agnostic Coding Agent Harness";

    for cols in widths {
        let size = make_size(cols, 24);
        let expected_height = banner_height(size);
        let clamped_cols = cols.clamp(24, 120) as usize;

        for frame in 0..=FINAL_BANNER_FRAME {
            let banner = render_banner_frame(title, size, frame);
            let lines: Vec<&str> = banner.split('\n').collect();

            // Check line count
            assert_eq!(
                lines.len(),
                expected_height,
                "cols={}, frame={}: expected {} lines, got {}",
                cols,
                frame,
                expected_height,
                lines.len()
            );

            // Check each line width and border characters
            for (i, line) in lines.iter().enumerate() {
                let visible = visible_width(line);
                assert_eq!(
                    visible, clamped_cols,
                    "cols={}, frame={}, line={}: expected width {}, got {}",
                    cols, frame, i, clamped_cols, visible
                );

                // Check border characters (after stripping ANSI)
                let stripped = strip_ansi(line);
                let first = stripped.chars().next().unwrap();
                let last = stripped.chars().last().unwrap();

                if i == 0 {
                    assert_eq!(
                        first, '╭',
                        "cols={}, frame={}: top-left corner",
                        cols, frame
                    );
                    assert_eq!(
                        last, '╮',
                        "cols={}, frame={}: top-right corner",
                        cols, frame
                    );
                } else if i == lines.len() - 1 {
                    assert_eq!(
                        first, '╰',
                        "cols={}, frame={}: bottom-left corner",
                        cols, frame
                    );
                    assert_eq!(
                        last, '╯',
                        "cols={}, frame={}: bottom-right corner",
                        cols, frame
                    );
                } else {
                    assert_eq!(
                        first, '│',
                        "cols={}, frame={}, line={}: left border",
                        cols, frame, i
                    );
                    assert_eq!(
                        last, '│',
                        "cols={}, frame={}, line={}: right border",
                        cols, frame, i
                    );
                }
            }
        }
    }
}

#[test]
fn test_animation_frame_progression_and_idempotency() {
    let title = "HyperCode — Provider-Agnostic Coding Agent Harness";
    let size = make_size(80, 24);

    // Frames should differ during animation (distinct swim poses)
    let frame_0 = render_banner_frame(title, size, 0);
    let frame_5 = render_banner_frame(title, size, 5);
    let frame_10 = render_banner_frame(title, size, 10);
    let frame_14 = render_banner_frame(title, size, 14);
    let frame_18 = render_banner_frame(title, size, 18);
    let frame_final = render_banner_frame(title, size, FINAL_BANNER_FRAME);

    assert_ne!(frame_0, frame_5, "frame 0 should differ from frame 5");
    assert_ne!(frame_5, frame_10, "frame 5 should differ from frame 10");
    assert_ne!(frame_10, frame_14, "frame 10 should differ from frame 14");
    assert_ne!(frame_14, frame_18, "frame 14 should differ from frame 18");
    assert_ne!(
        frame_18, frame_final,
        "frame 18 should differ from final frame"
    );

    // Past-final frames should be idempotent (same as final)
    let frame_final_plus_5 = render_banner_frame(title, size, FINAL_BANNER_FRAME + 5);
    assert_eq!(
        frame_final, frame_final_plus_5,
        "frame FINAL+5 should equal FINAL frame"
    );

    // render_banner_for_size should equal final frame
    let banner_for_size = render_banner_for_size(title, size);
    assert_eq!(
        frame_final, banner_for_size,
        "render_banner_for_size should equal final frame"
    );
}

#[test]
fn test_animation_enabled_env_flags() {
    type EnvLookup = Box<dyn Fn(&str) -> Option<String>>;

    // Helper to create env lookup from a map
    fn env_lookup_from_map(map: std::collections::HashMap<String, String>) -> EnvLookup {
        Box::new(move |key: &str| map.get(key).cloned())
    }

    // Interactive TTY with clean env → enabled
    let clean: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let lookup = env_lookup_from_map(clean);
    assert!(
        animation_enabled(&lookup, true),
        "clean env + tty should enable animation"
    );

    // Not a TTY → disabled
    assert!(
        !animation_enabled(&lookup, false),
        "non-tty should disable animation"
    );

    // HYPERCODE_NO_ANIMATION=1 → disabled
    let mut map = std::collections::HashMap::new();
    map.insert("HYPERCODE_NO_ANIMATION".to_string(), "1".to_string());
    let lookup = env_lookup_from_map(map);
    assert!(
        !animation_enabled(&lookup, true),
        "HYPERCODE_NO_ANIMATION=1 should disable"
    );

    // HYPERCODE_NO_ANIMATION=true → disabled
    let mut map = std::collections::HashMap::new();
    map.insert("HYPERCODE_NO_ANIMATION".to_string(), "true".to_string());
    let lookup = env_lookup_from_map(map);
    assert!(
        !animation_enabled(&lookup, true),
        "HYPERCODE_NO_ANIMATION=true should disable"
    );

    // NO_COLOR=1 → disabled
    let mut map = std::collections::HashMap::new();
    map.insert("NO_COLOR".to_string(), "1".to_string());
    let lookup = env_lookup_from_map(map);
    assert!(
        !animation_enabled(&lookup, true),
        "NO_COLOR=1 should disable"
    );

    // CI=true → disabled
    let mut map = std::collections::HashMap::new();
    map.insert("CI".to_string(), "true".to_string());
    let lookup = env_lookup_from_map(map);
    assert!(!animation_enabled(&lookup, true), "CI=true should disable");

    // CI=1 → disabled
    let mut map = std::collections::HashMap::new();
    map.insert("CI".to_string(), "1".to_string());
    let lookup = env_lookup_from_map(map);
    assert!(!animation_enabled(&lookup, true), "CI=1 should disable");

    // TERM=dumb → disabled
    let mut map = std::collections::HashMap::new();
    map.insert("TERM".to_string(), "dumb".to_string());
    let lookup = env_lookup_from_map(map);
    assert!(
        !animation_enabled(&lookup, true),
        "TERM=dumb should disable"
    );

    // TERM=xterm-256color → enabled
    let mut map = std::collections::HashMap::new();
    map.insert("TERM".to_string(), "xterm-256color".to_string());
    let lookup = env_lookup_from_map(map);
    assert!(
        animation_enabled(&lookup, true),
        "TERM=xterm-256color should enable"
    );
}
