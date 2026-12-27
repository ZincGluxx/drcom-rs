//! Exercise the real shared components with a software framebuffer and a mock clock.
//! Relative frame comparisons avoid font- and platform-specific golden files.
use super::*;
use i_slint_backend_testing::{TestingBackend, TestingBackendOptions};

fn init() {
    slint::platform::set_platform(Box::new(TestingBackend::new(TestingBackendOptions {
        mock_time: true,
        threading: false,
        renderer_name: Some("software".into()),
    })))
    .unwrap();
}

fn advance(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(ms));
    slint::platform::update_timers_and_animations();
}

fn frame(app: &AppWindow, ms: u64) -> image::RgbaImage {
    advance(ms);
    let pixels = app.window().take_snapshot().unwrap();
    image::RgbaImage::from_raw(pixels.width(), pixels.height(), pixels.as_bytes().to_vec()).unwrap()
}

fn show(mode: &str, scheme: i32, width: u32, height: u32) -> AppWindow {
    let w = AppWindow::new().unwrap();
    configure(&w, mode, scheme).unwrap();
    w.show().unwrap();
    w.window().set_size(slint::PhysicalSize::new(width, height));
    frame(&w, 1);
    frame(&w, 500);
    w
}

fn indicator(frame: &image::RgbaImage, color: slint::Color) -> u32 {
    scaled_indicator(frame, color, 1.)
}

fn scaled_indicator(frame: &image::RgbaImage, color: slint::Color, scale: f32) -> u32 {
    // Just below the top of the pill, above the glyph and label.
    let y = frame.height() - (56. * scale).round() as u32;
    let pixels: Vec<_> = (0..frame.width())
        .filter(|&x| frame.get_pixel(x, y).0 == [color.red(), color.green(), color.blue(), 255])
        .collect();
    assert!(
        (20. * scale..=57. * scale).contains(&(pixels.len() as f32)),
        "navigation pill missing or clipped at width {}",
        frame.width()
    );
    (pixels[pixels.len() / 2] as f32 / scale).round() as u32
}

#[test]
fn navigation_tracks_resize_and_interrupted_springs() {
    init();
    for (scheme, custom_chrome) in [(1, false), (2, true)] {
        let w = show("settings-tab", scheme, 540, 700);
        w.set_custom_chrome(custom_chrome);
        let color = w.global::<Theme>().get_secondary_container();
        w.window().set_size(slint::PhysicalSize::new(360, 410));
        assert!(indicator(&frame(&w, 1), color).abs_diff(300) <= 1);
        let mut moved = false;
        for tab in [0, 2, 1, 0, 2] {
            w.set_active_tab(tab);
            for width in [360, 400, 540, 360] {
                w.window().set_size(slint::PhysicalSize::new(width, 410));
                let x = indicator(&frame(&w, 16), color);
                assert!(x + 1 >= width / 6 && x <= width * 5 / 6 + 2);
                moved |= x > width / 6 + 2 && x < width * 5 / 6 - 2;
            }
        }
        assert!(moved);
        assert!(indicator(&frame(&w, 500), color).abs_diff(300) <= 1);
        w.global::<Theme>().set_reduced_motion(true);
        w.set_active_tab(0);
        assert!(indicator(&frame(&w, 1), color).abs_diff(60) <= 1);
        w.hide().unwrap();
    }
}

#[test]
fn navigation_settles_without_bouncing_back_at_fractional_scale() {
    use slint::platform::WindowEvent;
    init();
    let w = show("settings-tab", 1, 540, 700);
    let color = w.global::<Theme>().get_secondary_container();
    let scale = 1.25;
    w.window().dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    // Slint 1.19's test adapter assumes 1x in set_size. Size the framebuffer
    // first, then supply the logical dimensions as a desktop backend would.
    let size = slint::LogicalSize::new(360., 420.);
    w.window().set_size(size.to_physical(scale));
    w.window().dispatch_event(WindowEvent::Resized { size });
    let center = |ms| scaled_indicator(&frame(&w, ms), color, scale);
    assert!(center(1).abs_diff(300) <= 1);
    for (tab, target) in [(0, 60), (1, 180), (2, 300)] {
        w.set_active_tab(tab);
        center(1);
        // Spring duration is the natural period, not a deadline. Sampling
        // only the last frame misses a rebound out of the selected tab.
        for ms in [260, 40, 40, 100, 180] {
            let x = center(ms);
            assert!(x.abs_diff(target) <= 2, "tab {tab} rebounded to {x}");
        }
    }
}

#[test]
fn wave_moves_only_while_authenticating_or_reconnecting() {
    init();
    let w = show("connecting", 1, 400, 500);
    for (phase, reduced, moving) in [
        (1, false, true),
        (5, false, false),
        (3, false, true),
        (4, false, false),
        (1, true, false),
        (1, false, true),
    ] {
        w.set_connection_phase(phase);
        w.global::<Theme>().set_reduced_motion(reduced);
        frame(&w, 1);
        let a = frame(&w, 500);
        let b = frame(&w, 40);
        assert_eq!(a != b, moving, "phase {phase}, reduced {reduced}");
    }
    configure(&w, "connected", 1).unwrap();
    frame(&w, 1);
    let online = frame(&w, 500);
    assert!(online == frame(&w, 40), "success must stop the wave");
}

#[test]
fn completed_download_stays_inside_panel_during_resize() {
    init();
    let w = show("download", 2, 540, 700);
    w.set_update_progress(100);
    frame(&w, 1);
    frame(&w, 500);
    w.window().set_size(slint::PhysicalSize::new(360, 410));
    let compact = frame(&w, 1);
    assert!(
        compact == frame(&w, 500),
        "resizing changed completed progress"
    );
    assert!(compact == frame(&w, 40));
}

#[test]
fn pressing_primary_button_changes_corners_without_moving_content() {
    use slint::platform::{PointerEventButton, WindowEvent};
    init();
    let w = show("idle", 1, 360, 410);
    let idle = frame(&w, 1);
    // Compact layout has a fixed-height pair of fields above the primary action.
    let position = slint::LogicalPosition::new(116., 198.);
    let button = PointerEventButton::Left;
    w.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    frame(&w, 1);
    let pressed = frame(&w, 350);
    assert_ne!(idle.get_pixel(21, 179), pressed.get_pixel(21, 179));
    // Solid white label and icon pixels should stay put while the surface darkens.
    let mut ink = 0;
    for y in 180..216 {
        for x in 38..205 {
            if idle.get_pixel(x, y).0 == [255; 4] {
                assert_eq!(idle.get_pixel(x, y), pressed.get_pixel(x, y));
                ink += 1;
            }
        }
    }
    assert!(ink > 10);
    w.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    frame(&w, 1);
    let released = frame(&w, 350);
    assert_eq!(idle.get_pixel(21, 179), released.get_pixel(21, 179));
}

#[test]
fn switches_and_color_choices_settle_and_respect_reduced_motion() {
    init();
    let w = show("settings-tab", 1, 400, 500);
    let on = frame(&w, 1);
    w.set_auto_login(false);
    frame(&w, 1);
    let mid = frame(&w, 65);
    let off = frame(&w, 350);
    assert!(mid != on && mid != off);
    w.global::<Theme>().set_reduced_motion(true);
    w.set_auto_login(true);
    assert!(on == frame(&w, 1));
    w.hide().unwrap();

    let w = show("appearance", 1, 540, 700);
    let theme = w.global::<Theme>();
    let blue = frame(&w, 1);
    theme.set_draft(slint::Color::from_rgb_u8(0x67, 0x42, 0xb9));
    frame(&w, 1);
    let mid = frame(&w, 60);
    let purple = frame(&w, 400);
    assert!(blue != mid && mid != purple);
    theme.set_draft_reduced(true);
    frame(&w, 350);
    theme.set_draft(theme.get_applied());
    let immediate = frame(&w, 1);
    assert!(immediate == frame(&w, 350));
}
