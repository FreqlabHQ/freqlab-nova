//! Nova Drive through its CLAP entry: a "scale" layout tells the host to keep the design's
//! aspect ratio while resizing, and hosts that count physical pixels get sizes at their
//! scale.
#![cfg(not(target_os = "linux"))]

use nova::plugin::testing::ClapTestHost;

fn host() -> ClapTestHost {
    nova::test_host!(nova_drive, inactive)
}

#[test]
fn the_editor_resizes_at_the_designs_aspect_ratio() {
    let host = host();
    host.with_gui(|gui| {
        assert_eq!(gui.size(), Some((480, 300)));
        assert!(gui.can_resize());
        let hints = gui.resize_hints().expect("resize hints");
        assert!(hints.can_resize_horizontally && hints.can_resize_vertically);
        assert!(hints.preserve_aspect_ratio);
        assert_eq!(
            (hints.aspect_ratio_width, hints.aspect_ratio_height),
            (8, 5)
        );
        // A host dragging the right edge: the height follows.
        assert_eq!(gui.adjust_size(800, 300), Some((800, 500)));
        // Past max_size or under min_size: the nearest size at 8:5.
        assert_eq!(gui.adjust_size(4000, 4000), Some((1440, 900)));
        assert_eq!(gui.adjust_size(10, 10), Some((384, 240)));
    })
    .expect("the plugin has an editor");
}

#[test]
fn physical_pixel_hosts_get_the_design_at_their_scale() {
    let host = host();
    host.with_gui(|gui| {
        // Cocoa sizes are points: the editor refuses a scale on macOS and keeps its size.
        // Elsewhere a 200 % display doubles the pixels, and the limits with them.
        let applied = gui.set_scale(2.0);
        assert_eq!(applied, !cfg!(target_os = "macos"));
        let expected = if applied { (960, 600) } else { (480, 300) };
        assert_eq!(gui.size(), Some(expected));
        assert_eq!(
            gui.adjust_size(4000, 4000),
            Some((expected.0 * 3, expected.1 * 3))
        );
    })
    .expect("the plugin has an editor");
}
