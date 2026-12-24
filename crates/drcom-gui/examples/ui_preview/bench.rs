//! Deterministic full snapshots, excluding sleeps and PNG encoding from the samples.
use super::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.
}

fn measure(
    n: usize,
    delay: u64,
    mut task: impl FnMut(usize) -> PreviewResult,
) -> Result<Value, Box<dyn std::error::Error>> {
    let mut samples = Vec::with_capacity(n);
    for i in 0..n {
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        let start = Instant::now();
        task(i)?;
        samples.push(ms(start));
    }
    samples.sort_by(f64::total_cmp);
    Ok(
        json!({"n":n, "p50_ms":samples[n.div_ceil(2)-1], "p95_ms":samples[(95*n).div_ceil(100)-1],
        "mean_ms":samples.iter().sum::<f64>() / n as f64, "max_ms":samples[n-1]}),
    )
}

fn snapshot(w: &AppWindow) -> PreviewResult {
    std::hint::black_box(w.window().take_snapshot()?);
    Ok(())
}

fn scenarios(out: &mut Value) -> PreviewResult {
    for (mode, scheme, compact) in [
        ("idle", 1, false),
        ("idle", 2, true),
        ("connecting", 1, false),
        ("connected", 1, false),
        ("connected", 2, false),
        ("failure-expanded", 1, false),
        ("arrears", 1, false),
        ("network-tab", 1, false),
        ("network", 2, false),
        ("settings-tab", 1, false),
        ("update", 1, false),
    ] {
        let w = AppWindow::new()?;
        configure(&w, mode, scheme)?;
        w.show()?;
        let (width, height) = if compact { (360, 410) } else { CLIENT_SIZE };
        w.window()
            .set_size(slint::LogicalSize::new(width as f32, height as f32));
        slint::platform::update_timers_and_animations();
        snapshot(&w)?;
        std::thread::sleep(Duration::from_millis(420));
        slint::platform::update_timers_and_animations();
        let pixels = w.window().take_snapshot()?;
        let size = (pixels.width(), pixels.height());
        let scale = w.window().scale_factor();
        assert_eq!(
            size,
            (
                (width as f32 * scale).round() as u32,
                (height as f32 * scale).round() as u32
            )
        );
        let name = format!(
            "{}{}_{}",
            mode.replace('-', "_"),
            if compact { "_360x410" } else { "" },
            if scheme == 1 { "light" } else { "dark" }
        );
        let mut frames = measure(40, 0, |_| snapshot(&w))?;
        frames["size"] = json!(size);
        frames["scale"] = json!(scale);
        out["frames_40"][&name] = frames;
        if mode == "connected" {
            out["online_ticks_60"][&name] = measure(60, 0, |i| {
                w.set_duration(format!("12 分 {i:02} 秒").into());
                snapshot(&w)
            })?;
        }
        w.hide()?;
    }
    Ok(())
}

fn interactions(out: &mut Value) -> PreviewResult {
    let w = AppWindow::new()?;
    configure(&w, "connecting", 1)?;
    appearance::bind(&w);
    w.show()?;
    let theme = w.global::<Theme>();
    for (key, reduced) in [("static", true), ("wave", false)] {
        theme.set_reduced_motion(reduced);
        snapshot(&w)?;
        std::thread::sleep(Duration::from_millis(420));
        slint::platform::update_timers_and_animations();
        out[key] = measure(30, 34, |_| {
            slint::platform::update_timers_and_animations();
            snapshot(&w)
        })?;
    }
    theme.invoke_begin_editor(1);
    theme.invoke_choose_source(2);
    snapshot(&w)?;
    out["recolor"] = measure(40, 0, |i| {
        theme.invoke_select_color(slint::Color::from_rgb_u8(32 + i as u8 * 4, 112, 156));
        slint::platform::update_timers_and_animations();
        snapshot(&w)
    })?;
    w.hide()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("fixture.jpg");
    image::RgbImage::from_fn(3840, 2160, |x, y| {
        image::Rgb([(x / 16) as u8, (y / 9) as u8, 144])
    })
    .save(&path)?;
    out["wallpaper_4k_jpeg"] = measure(10, 0, |_| {
        std::hint::black_box(appearance::extract(&path)?);
        Ok(())
    })?;
    Ok(())
}

pub(super) fn run(destination: String) -> PreviewResult {
    let start = Instant::now();
    let window = AppWindow::new()?;
    configure(&window, "idle", 1)?;
    window.show()?;
    let setup = ms(start);
    let result = Rc::new(Cell::new(None));
    let done = result.clone();
    let weak = window.as_weak();
    slint::Timer::single_shot(Duration::from_millis(100), move || {
        let run = || -> PreviewResult {
            let w = weak.upgrade().ok_or("closed")?;
            let first = Instant::now();
            snapshot(&w)?;
            let mut out = json!({"startup":{"cold":{"total_active_ms":setup+ms(first)}}});
            scenarios(&mut out)?;
            interactions(&mut out["interactive"])?;
            std::fs::write(destination, serde_json::to_string_pretty(&out)?)?;
            Ok(())
        };
        done.set(Some(run()));
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop()?;
    result.take().ok_or("benchmark closed early")?
}
