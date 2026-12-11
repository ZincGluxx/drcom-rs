//! Render the real UI with synthetic data, without loading credentials or networking.
//!
//! Usage: `ui_preview <out.png> [360] [410] [mode] [auto|light|dark]`.
//! Supported modes: `idle` (default), `connected`, `failure`, `arrears`,
//! `network-tab`, `settings-tab`, `settings-no-tray`, `network`.
//! The legacy size arguments must match the Windows baseline. The preview lets
//! Slint choose the real window size and verifies the snapshot at the current DPI.
//! `light`/`dark` override the client palette only; no OS settings are changed.
use slint::ComponentHandle;
use std::{cell::Cell, rc::Rc};

type PreviewResult = Result<(), Box<dyn std::error::Error>>;
const CLIENT_SIZE: (u32, u32) = (360, 410);
slint::include_modules!();

fn ui_font_family() -> &'static str {
    if cfg!(target_os = "windows") {
        "Microsoft YaHei UI"
    } else if cfg!(target_os = "macos") {
        "PingFang SC"
    } else {
        "Noto Sans CJK SC"
    }
}

fn main() -> PreviewResult {
    let mut args = std::env::args().skip(1);
    let destination = args.next().ok_or("provide an output PNG path")?;
    let width: u32 = args
        .next()
        .unwrap_or_else(|| CLIENT_SIZE.0.to_string())
        .parse()?;
    let height: u32 = args
        .next()
        .unwrap_or_else(|| CLIENT_SIZE.1.to_string())
        .parse()?;
    if (width, height) != CLIENT_SIZE {
        return Err("the client area is fixed at 360×410 logical pixels".into());
    }
    let mode = args.next().unwrap_or_else(|| "idle".into());
    let scheme = match args.next().as_deref() {
        None | Some("auto") => 0,
        Some("light") => 1,
        Some("dark") => 2,
        Some(other) => return Err(format!("unknown colour scheme: {other}").into()),
    };
    let app = AppWindow::new()?;
    app.global::<Theme>().set_scheme_override(scheme);
    app.set_ui_font_family(ui_font_family().into());
    app.set_app_version(env!("CARGO_PKG_VERSION").into());
    app.set_adapter_available(true);
    app.set_username("示例账号".into());
    app.set_status_detail("网卡已就绪，填写账号后即可连接".into());
    app.set_adapter_name("以太网 · Realtek PCIe GbE".into());
    app.set_ipv4_address("10.0.0.9".into());
    app.set_gateway("10.0.0.1".into());
    app.set_dns("10.0.0.1, 1.1.1.1".into());
    app.set_ipv6("2001:db8::1234".into());

    match mode.as_str() {
        "connected" => {
            app.set_online(true);
            app.set_session_active(true);
            app.set_connection_phase(2);
            app.set_connection_state("已连接".into());
            app.set_status_detail("已通过校园网认证，正在保持在线".into());
            app.set_duration("12 分 34 秒".into());
            app.set_campus_page_status("此程序 UDP 保活已建立".into());
            app.set_password("example-secret".into());
            app.set_config_status("已记住你的账号".into());
            app.set_balance_available(true);
            app.set_balance_status(1);
            app.set_balance_display("预计余额 160 元".into());
            app.set_balance_note(
                "记录于 2026-10（160 元），按每月 20 元估算（2 月/7 月免扣）".into(),
            );
        }
        "failure" => {
            let failure = "Windows 阻止了客户端使用网络，可能是端口被系统保留或安全软件拦截。";
            app.set_status_detail("本次连接未成功，请查看下方说明".into());
            app.set_last_failure(failure.into());
            app.set_last_failure_source("网络连接".into());
            app.set_last_failure_stage("网络通信".into());
            app.set_last_failure_code("NETWORK-PermissionDenied".into());
            app.set_last_failure_time("2026-10-16 10:29:43".into());
            app.set_last_failure_duration("1.2 秒".into());
            app.set_last_failure_retry("不会自动重试".into());
            app.set_failure_details_expanded(true);
            app.set_campus_state(1);
            app.set_campus_result("可达 · 2 ms".into());
            app.set_ipv4_state(3);
            app.set_ipv4_result("外网不可达".into());
            app.set_ipv6_state(2);
            app.set_ipv6_result("无 IPv6 地址".into());
        }
        "arrears" => {
            app.set_status_detail("账号已欠费，请缴费后重试".into());
            app.set_last_failure("校园网账号已欠费或停机，本次登录被拒绝。".into());
            app.set_last_failure_source("认证服务器".into());
            app.set_last_failure_stage("认证登录".into());
            app.set_last_failure_code("AUTH-Arrears".into());
            app.set_last_failure_time("2026-10-16 10:29:43".into());
            app.set_last_failure_duration("0.4 秒".into());
            app.set_last_failure_retry("不会自动重试".into());
            app.set_failure_arrears(true);
            app.set_arrears_dialog_visible(true);
            app.set_arrears_message("当前校园网账号余额不足或已欠费停机。".into());
            app.set_balance_available(true);
            app.set_balance_status(3);
            app.set_balance_display("预计欠费 20 元".into());
        }
        "network-tab" => {
            app.set_active_tab(1);
            app.set_campus_page_status("网页状态未知（尚未登录或未检测到网页）".into());
            app.set_campus_state(1);
            app.set_campus_result("可达 · 2 ms".into());
            app.set_ipv4_state(2);
            app.set_ipv4_result("需校园网认证（被网关拦截）".into());
            app.set_ipv6_state(3);
            app.set_ipv6_result("外网不可达".into());
            app.set_probe_detail("connect.rom.miui.com 返回 HTTP 302（需先完成校园网认证）".into());
            app.set_balance_available(true);
            app.set_balance_status(1);
            app.set_balance_display("预计余额 160 元".into());
            app.set_balance_note(
                "记录于 2026-10（160 元），按每月 20 元估算（2 月/7 月免扣）".into(),
            );
        }
        "settings-tab" | "settings-no-tray" => {
            app.set_active_tab(2);
            app.set_tray_available(mode == "settings-tab");
            app.set_auto_login(true);
            app.set_auto_reconnect(true);
            app.set_start_with_windows(false);
            app.set_minimize_to_tray(true);
            app.set_open_portal_on_login(true);
            app.set_disable_ipv6(false);
            app.set_config_status("已记住你的账号".into());
        }
        "network" => {
            app.set_network_editor_visible(true);
            app.set_edit_adapter_name("以太网 · 示例网卡".into());
            app.set_edit_ip("10.0.0.9".into());
            app.set_edit_mask("255.255.255.0".into());
            app.set_edit_gateway("10.0.0.1".into());
            app.set_edit_dns("1.1.1.1".into());
            app.set_mac_mismatch_warning(
                "当前网卡 MAC（AA:BB:CC:DD:EE:FF）与自助平台登记 MAC（11:22:33:44:55:66）不一致，请检查随机 MAC 或切换物理网卡"
                    .into(),
            );
            app.set_network_message("应用时会请求管理员权限，并可能短暂中断此网卡的连接。".into());
        }
        "idle" => {}
        _ => return Err(format!("unknown preview mode: {mode}").into()),
    }

    app.show()?;
    let window = app.as_weak();
    let result = Rc::new(Cell::new(None));
    let callback_result = result.clone();
    slint::Timer::single_shot(std::time::Duration::from_millis(600), move || {
        let capture = || -> PreviewResult {
            let app = window.upgrade().ok_or("preview window closed")?;
            let scale = app.window().scale_factor();
            let pixels = app.window().take_snapshot()?;
            let expected = slint::LogicalSize::new(CLIENT_SIZE.0 as f32, CLIENT_SIZE.1 as f32)
                .to_physical(scale);
            let actual = (pixels.width(), pixels.height());
            // Platforms can round fractional monitor scale in either direction.
            if actual.0.abs_diff(expected.width) > 1 || actual.1.abs_diff(expected.height) > 1 {
                return Err(format!(
                    "unexpected client size {actual:?} at {scale}×; expected {expected:?}"
                )
                .into());
            }
            let theme = app.global::<Theme>();
            let bg = theme.get_window_background();
            if mode != "arrears"
                && pixels.as_bytes().get(..4)
                    != Some(&[bg.red(), bg.green(), bg.blue(), bg.alpha()])
            {
                return Err("top-left client pixel does not match the resolved theme".into());
            }
            eprintln!(
                "{mode}: {}×{} physical pixels at {scale}×, dark={}",
                actual.0,
                actual.1,
                theme.get_dark()
            );

            let file = std::fs::File::create(destination)?;
            let mut encoder = png::Encoder::new(file, pixels.width(), pixels.height());
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(pixels.as_bytes())?;
            writer.finish()?;
            Ok(())
        };
        callback_result.set(Some(capture()));
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop()?;
    result.take().ok_or("preview closed before capture")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::{Key, WindowEvent};

    fn app() -> AppWindow {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        app.show().unwrap();
        app.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        app
    }

    fn key(app: &AppWindow, key: impl Into<slint::SharedString>) {
        let text = key.into();
        app.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        app.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    }

    #[test]
    fn tab_bar_arrows_and_keyboard_login_follow_visual_order() {
        let app = app();
        key(&app, Key::Tab);
        key(&app, Key::RightArrow);
        assert_eq!(app.get_active_tab(), 1);
        key(&app, Key::LeftArrow);
        key(&app, Key::LeftArrow);
        assert_eq!(app.get_active_tab(), 2, "Left wraps around the tab bar");
        key(&app, Key::RightArrow);
        assert_eq!(app.get_active_tab(), 0);

        let connects = Rc::new(Cell::new(0));
        let calls = connects.clone();
        app.on_connect_requested(move |username, password, _| {
            assert_eq!(username, "u");
            assert_eq!(password, "p");
            calls.set(calls.get() + 1);
        });
        key(&app, Key::Tab); // Refresh in the hero.
        key(&app, Key::Tab);
        key(&app, "u");
        assert_eq!(app.get_username(), "u");
        key(&app, Key::Tab);
        key(&app, "p");
        assert_eq!(app.get_password(), "p");
        key(&app, Key::Return);
        assert_eq!(connects.get(), 1);
        key(&app, Key::Tab);
        key(&app, Key::Return); // Password reveal, not login.
        assert_eq!(connects.get(), 1);
        key(&app, Key::Tab);
        key(&app, " "); // Connect button.
        assert_eq!(connects.get(), 2);
    }

    #[test]
    fn settings_has_a_keyboard_quit_action_when_close_cannot_release_to_tray() {
        let app = app();
        app.set_tray_available(false);
        let quits = Rc::new(Cell::new(0));
        let calls = quits.clone();
        app.on_quit_requested(move || calls.set(calls.get() + 1));

        key(&app, Key::Tab);
        key(&app, Key::LeftArrow);
        assert_eq!(app.get_active_tab(), 2);
        key(&app, Key::Tab);
        key(&app, " ");
        assert!(
            app.get_auto_login(),
            "the first settings switch is keyboard-operable"
        );
        for _ in 0..10 {
            key(&app, Key::Tab);
        }
        key(&app, Key::Return);
        assert_eq!(quits.get(), 1);
    }

    #[test]
    fn arrears_overlay_owns_tab_and_escape_even_when_it_opens_over_an_input() {
        let app = app();
        let dismisses = Rc::new(Cell::new(0));
        let calls = dismisses.clone();
        app.on_dismiss_arrears_dialog_requested(move || calls.set(calls.get() + 1));
        let payments = Rc::new(Cell::new(0));
        let calls = payments.clone();
        app.on_open_pay_url_requested(move || calls.set(calls.get() + 1));

        key(&app, Key::Tab);
        key(&app, Key::Tab); // Refresh in the hero.
        key(&app, Key::Tab);
        key(&app, "u");
        assert_eq!(app.get_username(), "u");
        app.set_arrears_dialog_visible(true);
        // Render/property evaluation normally instantiates the conditional view.
        // Dispatching an innocuous release also gives the headless tree a turn.
        app.window()
            .dispatch_event(WindowEvent::KeyReleased { text: "q".into() });
        key(&app, "x");
        assert_eq!(app.get_username(), "u", "underlying input kept focus");
        key(&app, Key::Tab);
        key(&app, Key::Return);
        assert_eq!(payments.get(), 1);
        key(&app, Key::Backtab);
        key(&app, Key::Backtab);
        key(&app, Key::Return);
        assert_eq!(payments.get(), 2, "reverse traversal escaped the modal");
        key(&app, Key::Escape);
        assert!(!app.get_arrears_dialog_visible());
        assert_eq!(dismisses.get(), 1);
    }
}
