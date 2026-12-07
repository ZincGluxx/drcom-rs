//! Render the real UI with synthetic data, without loading credentials or networking.
//!
//! Usage: `ui_preview <out.png> [width] [height] [mode] [auto|light|dark]`.
//! Supported modes: `idle` (default), `connected`, `failure`, `arrears`,
//! `network-tab`, `settings-tab`, `network`.
//! The last argument pins the colour scheme, which is the only way to capture the
//! dark palette on a machine whose Windows theme is light.
use slint::ComponentHandle;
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let destination = std::env::args()
        .nth(1)
        .ok_or("provide an output PNG path")?;
    let width: f32 = std::env::args().nth(2).unwrap_or("360".into()).parse()?;
    let height: f32 = std::env::args().nth(3).unwrap_or("410".into()).parse()?;
    let app = AppWindow::new()?;
    // 0 = follow the system, 1 = light, 2 = dark (see `Theme.scheme-override`).
    let scheme = match std::env::args().nth(5).as_deref() {
        Some("light") => 1,
        Some("dark") => 2,
        _ => 0,
    };
    app.global::<Theme>().set_scheme_override(scheme);
    eprintln!(
        "scheme-override={} dark={} window-background={:?}",
        app.global::<Theme>().get_scheme_override(),
        app.global::<Theme>().get_dark(),
        app.global::<Theme>().get_window_background()
    );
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

    match std::env::args().nth(4).as_deref() {
        Some("connected") => {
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
        Some("failure") => {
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
        Some("arrears") => {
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
        Some("network-tab") => {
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
        Some("settings-tab") => {
            app.set_active_tab(2);
            app.set_auto_login(true);
            app.set_auto_reconnect(true);
            app.set_start_with_windows(false);
            app.set_minimize_to_tray(true);
            app.set_open_portal_on_login(true);
            app.set_disable_ipv6(false);
            app.set_config_status("已记住你的账号".into());
        }
        Some("network") => {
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
        _ => {}
    }

    app.window()
        .set_size(slint::LogicalSize::new(width, height));
    app.show()?;
    let window = app.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(600), move || {
        let app = window.upgrade().unwrap();
        let pixels = app.window().take_snapshot().expect("snapshot");
        let file = std::fs::File::create(destination).expect("PNG output");
        let mut encoder = png::Encoder::new(file, pixels.width(), pixels.height());
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG header");
        writer
            .write_image_data(pixels.as_bytes())
            .expect("PNG pixels");
        slint::quit_event_loop().unwrap();
    });
    slint::run_event_loop()?;
    Ok(())
}
