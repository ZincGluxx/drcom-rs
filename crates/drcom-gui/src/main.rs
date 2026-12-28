#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

//! DrCom 校园网助手（Rust 重写）图形入口。
//!
//! The application backend lives in `drcom-service`; this binary only owns the
//! Slint window and, in `ui_backend`, the glue that mirrors service snapshots
//! into it. The headless equivalents are `drcom-cli` and `drcom-daemon`.
//!
//! The window is built on demand and dropped again when the user closes it to the
//! tray. Slint's software renderer keeps a full-size target — and its backing
//! store — alive for as long as the component exists, which made the old
//! "hide the window but keep it around" path the single largest memory consumer
//! in this process. The tray, the session and the timer survive on their own.

mod appearance;
mod platform;
mod self_service_webview;
mod single_instance;
mod ui_backend;
mod updater;

slint::include_modules!();

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::ComponentHandle;

// Only the UI thread owns the Rc handles. Native listeners enqueue an event
// instead of waking a timer to poll a flag.
thread_local! {
    static SHOW:RefCell<Option<Rc<dyn Fn()>>> = const{RefCell::new(None)};
    static QUIT:RefCell<Option<Rc<ui_backend::Backend>>> = const{RefCell::new(None)};
}

fn request_show() {
    let _ = slint::invoke_from_event_loop(|| {
        SHOW.with_borrow(|show| {
            if let Some(open) = show {
                open();
            }
        });
    });
}

#[cfg(any(windows, target_os = "macos"))]
fn request_quit() {
    let _ = slint::invoke_from_event_loop(|| {
        QUIT.with_borrow(|backend| {
            if let Some(b) = backend {
                b.quit();
            }
        })
    });
}

#[cfg(unix)]
mod desktop_quit;

fn disconnect_copy(roll: u8) -> (&'static str, &'static str) {
    match roll {
        0 => ("我老了！退网！", "江湖再见，后会有期。"),
        1 => ("老了就退网", "是时候安享晚年了。"),
        _ => ("断开连接", ""),
    }
}

#[test]
fn disconnect_copy_has_two_rare_variants_in_twenty_slots() {
    let slots: Vec<_> = (0..20).map(disconnect_copy).collect();
    assert_eq!(slots[0], ("我老了！退网！", "江湖再见，后会有期。"));
    assert_eq!(slots[1], ("老了就退网", "是时候安享晚年了。"));
    assert!(slots[2..].iter().all(|slot| *slot == ("断开连接", "")));
}

// Slint creates the status button lazily. At cold start even the first
// timer can fire before AppKit has registered any windows.
#[cfg(appkit_tray)]
fn init_tray_template(weak: slint::Weak<AppTray>, retries: u8) {
    slint::Timer::single_shot(Duration::from_millis(50), move || {
        unsafe extern "C" {
            fn drcom_set_tray_template() -> bool;
        }
        let Some(tray) = weak.upgrade() else { return };
        // SAFETY: Slint runs this timer on the AppKit main thread.
        if unsafe { drcom_set_tray_template() } {
            return;
        }
        if retries > 0 {
            init_tray_template(weak, retries - 1);
        } else {
            tray.set_native_template(false);
        }
    });
}

fn main() -> Result<(), slint::PlatformError> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if arguments
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        println!(
            "DrCom 校园网助手 {}\n用法：drcom-campus [--tray | --silent | --background]\n再次启动会唤出已有实例；DRCOM_THEME=light|dark 可覆盖桌面配色，DRCOM_GUI_ISOLATED=1 可启动离线测试模式。",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }
    // Won before anything else: a second copy must never reach `AppTray::new`,
    // or the notification area ends up with one icon per copy.
    let isolated = std::env::var("DRCOM_GUI_ISOLATED").as_deref() == Ok("1");
    let mut instance_name = single_instance::app_name();
    if isolated {
        instance_name.push_str("-offline");
    }
    let instance = match single_instance::claim(&instance_name) {
        single_instance::Launch::Primary(instance) => instance,
        single_instance::Launch::Duplicate => return Ok(()),
        single_instance::Launch::Failed(error) => {
            return Err(slint::PlatformError::Other(format!(
                "无法建立单实例保护：{error}"
            )));
        }
    };

    // The backend is created once and shared for the life of the process: the
    // tray outlives every window, and a rebuilt window replays this snapshot.
    let service_options = if isolated {
        drcom_service::ServiceOptions::for_test()
    } else {
        drcom_service::ServiceOptions::default()
    };
    let service = drcom_service::Service::new(service_options);
    let tray = if platform::tray_available() {
        AppTray::new().ok()
    } else {
        None
    };
    // Tray support is optional on Linux (stock GNOME has no watcher).
    let tray = tray.filter(|tray| tray.show().is_ok());
    #[cfg(appkit_tray)]
    if let Some(tray) = &tray {
        tray.set_native_template(true);
        init_tray_template(tray.as_weak(), 5);
    }
    let backend = Rc::new(ui_backend::Backend::new(tray.as_ref(), service));
    // `None` is the normal resting state: a tray-only process with no window and
    // therefore no render target.
    let window: Rc<RefCell<Option<AppWindow>>> = Rc::new(RefCell::new(None));

    let timer = slint::Timer::default();

    // Hands the window — and with it the render target — back to the system.
    //
    // Hiding is not enough on Windows. Slint's software renderer presents with
    // damage (it only blits the region it repainted, see `present_with_damage` in
    // the winit backend), and softbuffer's buffer keeps whatever the last frame
    // left in it. While the window is off screen Windows repaints the client area
    // from the background brush, so after a plain hide/show the window comes back
    // with only the region that changed *since* the show painted — the top of the
    // window stays blank. winit does not report `Occluded` on Windows, so nothing
    // resets the renderer's partial-rendering cache in between.
    //
    // A window that goes to the tray is therefore destroyed instead of hidden,
    // and the next open builds a fresh one whose first frame is a full repaint.
    // That is also the memory the tray-only mode is supposed to be free of.
    let release_window: Rc<dyn Fn()> = {
        let backend = Rc::clone(&backend);
        let slot = Rc::clone(&window);
        Rc::new(move || {
            backend.unbind();
            // A rebuild satisfies whatever asked for the release.
            backend.clear_release_request();
            if let Some(released) = slot.borrow_mut().take() {
                let _ = released.hide();
            }
        })
    };
    // A close handler runs while its own component is still on the stack, so it
    // can only ask for the release on the next turn of the event loop.
    let release_window_later: Rc<dyn Fn()> = {
        let release = Rc::clone(&release_window);
        let backend = Rc::clone(&backend);
        Rc::new(move || {
            let release = Rc::clone(&release);
            let backend = Rc::clone(&backend);
            slint::Timer::single_shot(Duration::ZERO, move || {
                // A tray activation may already have consumed the request and
                // rebuilt the window. Never release that replacement.
                if backend.take_release_request() {
                    release();
                }
            });
        })
    };

    // Building the window is deferred to the first time it is actually needed.
    let open: Rc<dyn Fn()> = {
        let backend = Rc::clone(&backend);
        let slot = Rc::clone(&window);
        let release = Rc::clone(&release_window);
        let release_after_close = Rc::clone(&release_window_later);
        let release_on_hide = platform::can_release_window(tray.is_some());
        Rc::new(move || {
            // Something hid the window and the one-second timer has not picked
            // the request up yet: honour it now, or the window would be taken
            // away again right after being put on screen.
            if backend.take_release_request() {
                release();
            } else if let Some(on_screen) = slot
                .borrow()
                .as_ref()
                .filter(|window| window.window().is_visible())
            {
                on_screen.window().set_minimized(false);
                let _ = on_screen.show();
                return;
            }
            // Anything still in the slot is hidden, and a hidden window must not
            // be shown again — it would come back half painted.
            release();

            let built = match AppWindow::new() {
                Ok(built) => built,
                Err(error) => {
                    eprintln!("无法创建窗口：{error}");
                    return;
                }
            };
            // ConnectView is recreated on tab changes. Keep the draw on the window.
            let (label, hint) = disconnect_copy(fastrand::u8(0..20));
            built.set_disconnect_label(label.into());
            built.set_disconnect_hint(hint.into());
            built.set_custom_chrome(cfg!(target_os = "linux"));
            let minimizing = Rc::clone(&backend);
            let release = Rc::clone(&release_after_close);
            built.on_minimize_window_requested(move || {
                // Minimize never logs out, even when close-to-tray is disabled.
                minimizing.hide_to_tray("已最小化到后台");
                if release_on_hide {
                    release();
                }
            });

            // Slint's default response to the close button is to hide the window.
            // That is only half of what "关闭到托盘" means, so the decision is taken
            // here: hide and *release* the component when the option is on, and
            // otherwise hand over to the normal shutdown path — which logs out
            // first and only then ends the event loop. Returning `KeepWindowShown`
            // is what stops the window disappearing before that logout finishes.
            let closing = Rc::clone(&backend);
            let release = Rc::clone(&release_after_close);
            built.window().on_close_requested(move || {
                if closing.close_to_tray() {
                    if !release_on_hide {
                        slint::CloseRequestResponse::KeepWindowShown
                    } else {
                        release();
                        slint::CloseRequestResponse::HideWindow
                    }
                } else {
                    closing.quit();
                    slint::CloseRequestResponse::KeepWindowShown
                }
            });

            backend.bind(&built);
            if isolated {
                built.invoke_notify("离线测试模式，设置仅在本次运行中生效".into());
            }
            let _ = built.show();
            *slot.borrow_mut() = Some(built);
        })
    };

    SHOW.set(Some(Rc::clone(&open)));
    QUIT.set(Some(Rc::clone(&backend)));
    #[cfg(unix)]
    desktop_quit::install();

    let tick_backend = Rc::clone(&backend);
    let tick_open = Rc::clone(&open);
    let tick_release = Rc::clone(&release_window);
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(1),
        move || {
            #[cfg(unix)]
            if desktop_quit::take_signal() {
                tick_backend.quit();
                return;
            }
            // The session thread and the auto-hide after a login both go through
            // `hide_to_tray`, which only records the request: the component has to
            // be released here, where no window callback is on the stack.
            tick_backend.tick();
            if tick_backend.take_wake_request() {
                tick_open();
            }
            if tick_backend.take_release_request() {
                tick_release();
            }
        },
    );

    if let Some(tray) = &tray {
        let tray_open = Rc::clone(&open);
        tray.on_show_requested(move || tray_open());
        let disconnect = Rc::clone(&backend);
        tray.on_disconnect_requested(move || disconnect.disconnect());
        let show = Rc::clone(&open);
        let slot = Rc::clone(&window);
        tray.on_check_update_requested(move || {
            show();
            if let Some(w) = slot.borrow().as_ref() {
                w.invoke_check_update();
            }
        });
        let quit_backend = Rc::clone(&backend);
        tray.on_quit_requested(move || quit_backend.quit());
    }

    instance.listen(request_show);
    #[cfg(windows)]
    if let Err(error) = instance.listen_for_quit(request_quit) {
        eprintln!("无法监听安装程序退出请求：{error}");
    }

    // Accept the Linux branch's silent-start aliases as well as --tray.
    let start_hidden = arguments
        .iter()
        .any(|arg| matches!(arg.as_str(), "--tray" | "--silent" | "--background" | "-s"))
        || matches!(std::env::var("DRCOM_START_HIDDEN").as_deref(), Ok("1"))
        || std::env::var("DRCOM_SILENT").is_ok_and(|value| !value.is_empty() && value != "0");
    // Keep the same restorable entry for silent start as for close-to-background.
    if !start_hidden || !platform::can_release_window(tray.is_some()) {
        open();
        if start_hidden && let Some(window) = window.borrow().as_ref() {
            window.window().set_minimized(true);
        }
    }
    let result = slint::run_event_loop_until_quit();
    SHOW.set(None);
    QUIT.set(None);
    drop(instance);
    backend.finish_webview();
    result
}

#[cfg(test)]
mod theme_tests {
    //! The window paints its own surfaces instead of using the style's, so a broken
    //! dark mode does not crash anything — it just makes the text unreadable. These
    //! checks pin the contract rather than the exact colours: both schemes resolve,
    //! the text keeps a readable contrast against the surface behind it, and the two
    //! schemes are actually different.

    use super::{AppWindow, Theme};
    use slint::ComponentHandle;

    /// WCAG 2.1 contrast ratio between two opaque colours.
    fn contrast(a: slint::Color, b: slint::Color) -> f64 {
        fn luminance(colour: slint::Color) -> f64 {
            let channel = |value: u8| {
                let value = f64::from(value) / 255.0;
                if value <= 0.039_28 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(colour.red())
                + 0.7152 * channel(colour.green())
                + 0.0722 * channel(colour.blue())
        }
        let (one, other) = (luminance(a), luminance(b));
        let (lighter, darker) = if one > other {
            (one, other)
        } else {
            (other, one)
        };
        (lighter + 0.05) / (darker + 0.05)
    }

    #[test]
    fn linux_title_bar_routes_minimize_and_close_separately_at_both_size_limits() {
        use slint::platform::{PointerEventButton, WindowEvent};
        use std::cell::Cell;
        use std::rc::Rc;

        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().expect("headless Slint component");
        assert!(!app.get_custom_chrome());
        app.set_custom_chrome(true);
        let minimized = Rc::new(Cell::new(0));
        let closed = Rc::new(Cell::new(0));
        let count = Rc::clone(&minimized);
        app.on_minimize_window_requested(move || count.set(count.get() + 1));
        let count = Rc::clone(&closed);
        app.window().on_close_requested(move || {
            count.set(count.get() + 1);
            slint::CloseRequestResponse::KeepWindowShown
        });
        app.show().unwrap();
        for (width, height) in [(360., 410.), (540., 700.)] {
            app.window()
                .set_size(slint::LogicalSize::new(width, height));
            let click = |x| {
                let position = slint::LogicalPosition::new(x, 22.);
                let button = PointerEventButton::Left;
                app.window()
                    .dispatch_event(WindowEvent::PointerPressed { position, button });
                app.window()
                    .dispatch_event(WindowEvent::PointerReleased { position, button });
            };
            click(width - 68.);
            assert_eq!(minimized.replace(0), 1);
            assert_eq!(closed.get(), 0);
            click(width - 32.);
            assert_eq!(closed.replace(0), 1);
            assert_eq!(minimized.get(), 0);
        }
        app.hide().unwrap();
    }

    #[test]
    fn custom_seeds_and_pencil_examples_keep_contrast() {
        use drcom_core::preferences::{Appearance, ColorSource};
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let theme = app.global::<Theme>();
        for rgb in [
            [255, 255, 255],
            [0, 0, 0],
            [189, 83, 53],
            [0, 140, 121],
            [255, 255, 0],
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [128, 128, 128],
            [37, 99, 235],
        ] {
            crate::appearance::load(
                &app,
                Appearance {
                    source: ColorSource::Custom,
                    rgb,
                    reduced_motion: true,
                },
            );
            for mode in 1..=2 {
                theme.set_scheme_override(mode);
                for (bg, fg) in [
                    (theme.get_accent(), theme.get_primary_button_text()),
                    (theme.get_accent_pressed(), theme.get_primary_button_text()),
                    (theme.get_window_background(), theme.get_accent()),
                    (
                        theme.get_primary_container(),
                        theme.get_on_primary_container(),
                    ),
                    (
                        theme.get_secondary_container(),
                        theme.get_on_secondary_container(),
                    ),
                    (
                        theme.get_tertiary_container(),
                        theme.get_on_tertiary_container(),
                    ),
                ] {
                    assert!(
                        contrast(bg, fg) >= 4.5,
                        "seed {rgb:?}, mode {mode}, {bg:?}, {fg:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn both_colour_schemes_keep_the_text_readable() {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().expect("headless Slint component");
        let theme = app.global::<Theme>();
        let mut surfaces = Vec::new();
        for (scheme, name) in [(1, "light"), (2, "dark")] {
            theme.set_scheme_override(scheme);
            let surface = theme.get_surface_background();
            surfaces.push(surface);
            for (label, colour) in [
                ("heading", theme.get_heading_text()),
                ("body", theme.get_body_text()),
                ("muted", theme.get_muted_text()),
                ("accent", theme.get_accent()),
            ] {
                let ratio = contrast(surface, colour);
                assert!(
                    ratio >= 4.5,
                    "{name} scheme: {label} text only reaches {ratio:.2}:1 on the card surface"
                );
            }
            let hero = contrast(theme.get_hero_background(), theme.get_heading_text());
            assert!(
                hero >= 4.5,
                "{name} scheme: hero heading only reaches {hero:.2}:1"
            );
            // The status dot in the hero card is the one colour that has to stay
            // legible on the hero fill and still read as "connected".
            let online = contrast(theme.get_hero_background(), theme.get_online_text());
            assert!(
                online >= 4.5,
                "{name} scheme: online indicator only reaches {online:.2}:1"
            );
            for (label, bg, fg) in [
                (
                    "primary button",
                    theme.get_accent_primary_bg(),
                    theme.get_primary_button_text(),
                ),
                (
                    "primary hover",
                    theme.get_accent_hover(),
                    theme.get_primary_button_text(),
                ),
                (
                    "primary pressed",
                    theme.get_accent_pressed(),
                    theme.get_primary_button_text(),
                ),
                (
                    "danger hover",
                    theme.get_danger_hover(),
                    theme.get_danger_text(),
                ),
                (
                    "warning banner",
                    theme.get_warning_soft(),
                    theme.get_warning_text(),
                ),
                (
                    "secondary action",
                    theme.get_control_background(),
                    theme.get_accent(),
                ),
                (
                    "danger banner",
                    theme.get_danger_soft(),
                    theme.get_danger_text(),
                ),
                (
                    "online banner",
                    theme.get_online_soft(),
                    theme.get_online_text(),
                ),
                (
                    "input field",
                    theme.get_input_background(),
                    theme.get_heading_text(),
                ),
                (
                    "control button",
                    theme.get_control_background(),
                    theme.get_heading_text(),
                ),
            ] {
                let ratio = contrast(bg, fg);
                assert!(
                    ratio >= 4.5,
                    "{name} scheme: {label} only reaches {ratio:.2}:1"
                );
            }
        }
        // A dark scheme that resolves to the light palette would pass every contrast
        // check above and still be broken.
        assert_ne!(
            surfaces[0], surfaces[1],
            "the dark scheme paints the same card surface as the light one"
        );
    }
}

#[cfg(test)]
mod icon_tests {
    //! The window and tray icons come from `assets/`. Slint can only decode them
    //! because `Cargo.toml` switches on the `png` feature of the `image` crate —
    //! Slint itself pulls that crate in with no codecs at all. Drop the
    //! dependency and the icons silently become empty instead of failing to
    //! build, so the decoding is pinned down here.

    use std::path::Path;

    fn asset(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join(name)
    }

    #[test]
    fn the_slint_icons_decode_with_the_formats_enabled_for_this_build() {
        i_slint_backend_testing::init_no_event_loop();
        for (name, expected) in [("icon-32.png", 32), ("icon-128.png", 128)] {
            let path = asset(name);
            let image = slint::Image::load_from_path(&path)
                .unwrap_or_else(|_| panic!("{} could not be decoded", path.display()));
            let size = image.size();
            assert_eq!(
                (size.width, size.height),
                (expected, expected),
                "{} decoded to the wrong size",
                path.display()
            );
        }
    }

    #[test]
    fn the_windows_icon_taken_from_the_c_sharp_client_is_intact() {
        // build.rs feeds this file to rc.exe, so an accidental edit that is not
        // really an icon would otherwise only show up as a build warning.
        let bytes = std::fs::read(asset("icon.ico")).expect("assets/icon.ico");
        assert_eq!(
            u16::from_le_bytes([bytes[0], bytes[1]]),
            0,
            "icon.ico has a reserved field that is not zero"
        );
        assert_eq!(
            u16::from_le_bytes([bytes[2], bytes[3]]),
            1,
            "icon.ico is not an icon (type 1)"
        );
        assert!(
            u16::from_le_bytes([bytes[4], bytes[5]]) >= 1,
            "icon.ico carries no images"
        );
    }
}
