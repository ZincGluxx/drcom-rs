//! Theme editor. The only persistent wallpaper data is a single user-selected RGB value.
use crate::{AppWindow, Theme};
use drcom_core::preferences::{Appearance, ColorSource};
use slint::{Color, ComponentHandle, Image, ModelRc, SharedPixelBuffer, VecModel};
use std::{
    io,
    path::{Path, PathBuf},
};

fn rgb([r, g, b]: [u8; 3]) -> Color {
    Color::from_rgb_u8(r, g, b)
}
fn channels(c: Color) -> [u8; 3] {
    [c.red(), c.green(), c.blue()]
}

// Keep the seed intact in the picker. Limit luminance only for text and filled controls.
fn ink(c: Color) -> Color {
    let mut values = channels(c);
    for _ in 0..32 {
        let [r, g, b] = values.map(|v| {
            let x = v as f32 / 255.;
            if x <= 0.04045 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        });
        if 0.2126 * r + 0.7152 * g + 0.0722 * b <= 0.145 {
            break;
        }
        values = values.map(|x| (x as u16 * 95 / 100) as u8);
    }
    rgb(values)
}

pub fn load(w: &AppWindow, value: Appearance) {
    let t = w.global::<Theme>();
    t.set_source(match value.source {
        ColorSource::Theme => 0,
        ColorSource::Wallpaper => 1,
        ColorSource::Custom => 2,
    });
    let color = rgb(value.rgb);
    t.set_applied(color);
    t.set_applied_ink(ink(color));
    t.set_reduced_motion(value.reduced_motion);
}

pub fn selection(w: &AppWindow) -> Option<Appearance> {
    let t = w.global::<Theme>();
    t.get_editing().then(|| Appearance {
        source: match t.get_draft_source() {
            1 => ColorSource::Wallpaper,
            2 => ColorSource::Custom,
            _ => ColorSource::Theme,
        },
        rgb: channels(t.get_draft()),
        reduced_motion: t.get_draft_reduced(),
    })
}

fn parse_hex(s: &str) -> Option<Color> {
    let s = s.strip_prefix('#').unwrap_or(s);
    if s.len() != 6 || !s.bytes().all(|x| x.is_ascii_hexdigit()) {
        return None;
    }
    let n = u32::from_str_radix(s, 16).ok()?;
    Some(rgb([(n >> 16) as u8, (n >> 8) as u8, n as u8]))
}

fn preview(t: &Theme<'_>, c: Color, keep_hex: bool, keep_rgb: bool) {
    let [r, g, b] = channels(c);
    t.set_valid(true);
    t.set_draft(c);
    t.set_draft_ink(ink(c));
    if !keep_hex {
        t.set_hex(format!("#{r:02X}{g:02X}{b:02X}").into())
    }
    if !keep_rgb {
        t.set_red(r.to_string().into());
        t.set_green(g.to_string().into());
        t.set_blue(b.to_string().into());
    }
}

// Closures hold weak component handles so closing to tray releases all pixel buffers.
pub fn bind(w: &AppWindow) {
    let t = w.global::<Theme>();
    let weak = w.as_weak();
    t.on_select_color(move |c| {
        if let Some(w) = weak.upgrade() {
            preview(&w.global::<Theme>(), c, false, false)
        }
    });
    let weak = w.as_weak();
    t.on_edit_color(move |hex| {
        let Some(w) = weak.upgrade() else { return };
        let t = w.global::<Theme>();
        let c = if hex {
            parse_hex(&t.get_hex())
        } else {
            match [t.get_red(), t.get_green(), t.get_blue()].map(|x| x.parse::<u8>()) {
                [Ok(r), Ok(g), Ok(b)] => Some(rgb([r, g, b])),
                _ => None,
            }
        };
        if let Some(c) = c {
            preview(&t, c, hex, !hex)
        } else {
            t.set_valid(false)
        }
    });
    let weak = w.as_weak();
    t.on_sample(move |x, y, aspect| {
        let Some(w) = weak.upgrade() else { return };
        let t = w.global::<Theme>();
        if let Some(pixels) = t.get_wall_image().to_rgb8() {
            let width = pixels.width() as f32;
            let height = pixels.height() as f32;
            let scale = (width / aspect).min(height);
            let sx = ((x - 0.5) * aspect * scale + width / 2.).clamp(0., width - 1.) as usize;
            let sy = ((y - 0.5) * scale + height / 2.).clamp(0., height - 1.) as usize;
            let pixel = pixels.as_slice()[sy * pixels.width() as usize + sx];
            preview(&t, rgb([pixel.r, pixel.g, pixel.b]), false, false);
        }
    });
    let weak = w.as_weak();
    t.on_read_wallpaper(move |pick| {
        let Some(w) = weak.upgrade() else { return };
        let t = w.global::<Theme>();
        if t.get_loading() {
            return;
        }
        t.set_loading(true);
        t.set_wall_error("".into());
        let generation = t.get_generation();
        let weak = w.as_weak();
        std::thread::spawn(move || {
            let result = picture_path(pick).and_then(|path| path.map(|p| extract(&p)).transpose());
            let _ = weak.upgrade_in_event_loop(move |w| {
                let t = w.global::<Theme>();
                t.set_loading(false);
                if !t.get_editing() || generation != t.get_generation() || t.get_draft_source() != 1
                {
                    return;
                }
                match result {
                    Ok(Some((colors, thumb))) => {
                        let c = rgb(colors[0]);
                        t.set_wall_image(Image::from_rgb8(SharedPixelBuffer::clone_from_slice(
                            thumb.as_raw(),
                            thumb.width(),
                            thumb.height(),
                        )));
                        t.set_swatches(ModelRc::new(VecModel::from(
                            colors.into_iter().map(rgb).collect::<Vec<_>>(),
                        )));
                        preview(&t, c, false, false);
                    }
                    Ok(None) => {}
                    Err(_) => t.set_wall_error(
                        if pick {
                            "无法读取图片，请选择有效的 PNG、JPEG 或 BMP。"
                        } else {
                            "无法读取当前壁纸，已保留原配色。可选择本地图片或重试。"
                        }
                        .into(),
                    ),
                }
            });
        });
    });
}

fn picture_path(pick: bool) -> io::Result<Option<PathBuf>> {
    use std::process::Command;
    #[cfg(windows)]
    let output = {
        use std::os::windows::process::CommandExt;
        // Fixed commands only. The selected path is read from stdout, never executed.
        let script = if pick {
            r#"[Console]::OutputEncoding=[Text.Encoding]::UTF8
Add-Type -AssemblyName System.Windows.Forms
$d=New-Object System.Windows.Forms.OpenFileDialog
$d.Filter='Images|*.jpg;*.jpeg;*.png;*.bmp'
if($d.ShowDialog() -eq 'OK'){[Console]::Write($d.FileName)}"#
        } else {
            r#"[Console]::OutputEncoding=[Text.Encoding]::UTF8
$p=(Get-ItemProperty 'HKCU:\Control Panel\Desktop').WallPaper
if(!$p -or !(Test-Path -LiteralPath $p -PathType Leaf)){$p=Join-Path $env:APPDATA 'Microsoft\Windows\Themes\TranscodedWallpaper'}
[Console]::Write($p)"#
        };
        Command::new("powershell.exe")
            .args(["-NoProfile", "-STA", "-Command", script])
            .creation_flags(0x08000000)
            .output()?
    };
    #[cfg(target_os = "macos")]
    let output = Command::new("/usr/bin/osascript")
        .args([
            "-e",
            if pick {
                "POSIX path of (choose file of type {\"public.image\"})"
            } else {
                "tell application \"System Events\" to get picture of current desktop"
            },
        ])
        .output()?;
    #[cfg(target_os = "linux")]
    let output = if pick {
        Command::new("zenity")
            .args([
                "--file-selection",
                "--file-filter=Images | *.png *.jpg *.jpeg *.bmp",
            ])
            .output()
            .or_else(|_| {
                Command::new("kdialog")
                    .args(["--getopenfilename", ".", "*.png *.jpg *.jpeg *.bmp"])
                    .output()
            })?
    } else {
        Command::new("gsettings")
            .args(["get", "org.gnome.desktop.background", "picture-uri"])
            .output()?
    };
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let output = Command::new("false").output()?;
    if !output.status.success() {
        if pick && output.status.code() == Some(1) {
            return Ok(None);
        }
        return Err(io::Error::other("wallpaper unavailable"));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let path = text.trim().trim_matches('\'');
    if pick && path.is_empty() {
        return Ok(None);
    }
    let path = if let Some(uri) = path.strip_prefix("file://") {
        PathBuf::from(uri.replace("%20", " "))
    } else {
        PathBuf::from(path)
    };
    if !path.is_absolute() {
        return Err(io::Error::other("expected a local image"));
    }
    Ok(Some(path))
}

type Samples = (Vec<[u8; 3]>, image::RgbImage);
pub(crate) fn extract(path: &Path) -> io::Result<Samples> {
    use image::GenericImageView;
    let metadata = path.metadata()?;
    if !metadata.is_file() || metadata.len() > 64 * 1024 * 1024 {
        return Err(io::Error::other("image too large"));
    }
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12288);
    limits.max_image_height = Some(12288);
    limits.max_alloc = Some(192 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().map_err(io::Error::other)?;
    let (w, h) = img.dimensions();
    // Sample a bounded grid, independent of display resolution.
    let factor = 480.0 / w.max(h) as f64;
    let mut thumb = image::RgbImage::new(
        ((w as f64 * factor) as u32).max(1),
        ((h as f64 * factor) as u32).max(1),
    );
    let (tw, th) = thumb.dimensions();
    let mut bins = vec![[0u32; 4]; 4096];
    for (x, y, pixel) in thumb.enumerate_pixels_mut() {
        let [r, g, b, a] = img.get_pixel(x * w / tw, y * h / th).0;
        *pixel = image::Rgb([r, g, b]);
        if a < 128 {
            continue;
        }
        let key = ((r as usize >> 4) << 8) | ((g as usize >> 4) << 4) | (b as usize >> 4);
        let bin = &mut bins[key];
        for (s, v) in bin.iter_mut().zip([r, g, b, 1]) {
            *s += v as u32
        }
    }
    bins.retain(|b| b[3] > 0);
    bins.sort_unstable_by_key(|b| std::cmp::Reverse(b[3]));
    let mut colors = Vec::new();
    for [r, g, b, n] in bins {
        let c = [r, g, b].map(|x| (x / n) as u8);
        if colors.iter().all(|old: &[u8; 3]| {
            old.iter()
                .zip(c)
                .map(|(a, b)| i32::from(a.abs_diff(b)).pow(2))
                .sum::<i32>()
                > 1600
        }) {
            colors.push(c);
            if colors.len() == 6 {
                break;
            }
        }
    }
    if colors.is_empty() {
        return Err(io::Error::other("no visible pixels"));
    }
    Ok((colors, thumb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_synchronizes_valid_channels_and_cancel_restores_original() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        bind(&w);
        let t = w.global::<Theme>();
        t.set_scheme_override(1);
        t.invoke_begin_editor(2);
        t.invoke_choose_source(2);
        assert!(t.get_dark());
        assert_eq!(t.get_hex(), "#008C79");
        t.set_hex("#10ff39".into());
        t.invoke_edit_color(true);
        assert_eq!(
            [t.get_red(), t.get_green(), t.get_blue()].map(|v| v.to_string()),
            ["16", "255", "57"]
        );
        for invalid in ["", "0x102030", "１２３", "abcdefg", "-01234", "##ff3344"] {
            t.set_hex(invalid.into());
            t.invoke_edit_color(true);
            assert!(!t.get_valid());
        }
        t.set_green("256".into());
        t.invoke_edit_color(false);
        assert!(!t.get_valid());
        t.set_green("123".into());
        t.invoke_edit_color(false);
        assert!(t.get_valid());
        assert_eq!(t.get_hex(), "#107B39");
        t.set_draft_reduced(true);
        let saved = selection(&w).unwrap();
        assert_eq!(saved.rgb, [16, 123, 57]);
        assert_eq!(saved.source, ColorSource::Custom);
        assert!(saved.reduced_motion);
        t.invoke_close_editor();
        assert_eq!(t.get_accent(), rgb([37, 99, 235]));
        assert!(!t.get_reduce());
        assert!(!t.get_dark());
        load(&w, saved);
        assert!(t.get_reduce());
        assert_eq!(t.get_seed(), rgb(saved.rgb));
        assert_eq!(t.get_source(), 2);
        assert!(selection(&w).is_none());
    }

    #[test]
    fn extracts_dominant_colour_and_preserves_selected_pixel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wallpaper");
        let fixture = image::RgbaImage::from_fn(20, 10, |x, _| {
            if x < 14 {
                image::Rgba([37, 99, 235, 255])
            } else {
                image::Rgba([255, 104, 64, 255])
            }
        });
        fixture
            .save_with_format(&path, image::ImageFormat::Png)
            .unwrap();
        let (colors, thumb) = extract(&path).unwrap();
        assert_eq!(colors, [[37, 99, 235], [255, 104, 64]]);
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        bind(&w);
        let t = w.global::<Theme>();
        t.set_wall_image(Image::from_rgb8(SharedPixelBuffer::clone_from_slice(
            thumb.as_raw(),
            thumb.width(),
            thumb.height(),
        )));
        t.invoke_sample(0.95, 0.5, 4.0);
        assert_eq!(t.get_hex(), "#FF6840");
        t.invoke_close_editor();
        assert!(t.get_wall_image().to_rgb8().is_none());
        std::fs::write(&path, b"not an image").unwrap();
        assert!(extract(&path).is_err());
    }
}
