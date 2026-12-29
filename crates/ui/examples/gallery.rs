//! Every widget on screen, or written to a PNG:
//! `gallery [--theme light|dark] [--scale 1.5] [--png out.png]`
#[cfg(windows)]
#[path = "gallery/offscreen.rs"]
mod offscreen;
#[cfg(windows)]
#[path = "gallery/scene.rs"]
mod scene;
#[cfg(windows)]
#[path = "gallery/window.rs"]
mod window;

#[cfg(any(windows, test))]
fn options(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Option<(Option<std::path::PathBuf>, fast_ui::theme::Theme, f32)> {
    use fast_ui::theme::{DARK, LIGHT};
    use std::path::PathBuf;

    let (mut png, mut theme, mut scale) = (None, LIGHT, 1.0f32);
    while let Some(a) = args.next() {
        let value = args.next()?;
        match (a.to_str(), value.to_str()) {
            (Some("--png"), _) if !value.is_empty() && !value.as_encoded_bytes().starts_with(b"--") => {
                png = Some(PathBuf::from(value));
            }
            (Some("--theme"), Some("dark")) => theme = DARK,
            (Some("--theme"), Some("light")) => theme = LIGHT,
            (Some("--scale"), Some(s)) => scale = s.parse().ok().filter(|s| (0.5..=4.0).contains(s))?,
            _ => return None,
        }
    }
    Some((png, theme, scale))
}

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use fast_ui::paint::{Painter, Shape};

    let Some((png, theme, scale)) = options(std::env::args_os().skip(1)) else {
        eprintln!("usage: gallery [--theme light|dark] [--scale 0.5..4] [--png out.png]");
        std::process::exit(2);
    };
    let Some(path) = png else { return window::run(theme) };

    offscreen::com()?;
    let renderer = fast_ui::d2d::Renderer::new()?;
    let mut p = Painter::new(theme, scale, &renderer);
    let (w, h) = scene::sheet(&mut p);
    let shapes: Vec<Shape> = p.finish();
    let size = ((w * scale).ceil() as u32, (h * scale).ceil() as u32);
    let mut drawn = Ok(());
    let image = offscreen::render(size, 96.0 * scale, |t| drawn = renderer.draw(t, &shapes))?;
    drawn?;
    if let Some(folder) = path.parent().filter(|f| !f.as_os_str().is_empty()) {
        std::fs::create_dir_all(folder).map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
    }
    offscreen::save(&image, &path)
}

#[cfg(not(windows))]
fn main() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_invalid_arguments_are_rejected_before_rendering() {
        for args in [
            &["--png"][..], &["--png", ""], &["--png", "--theme"], &["--png", "--theme", "dark"],
            &["--scale"], &["--scale", "0"], &["--scale", "abc"], &["--scale", "5.0"],
            &["--scale", "inf"], &["--scale", "NaN"], &["--theme", "blue"], &["--unknown", "value"],
        ] {
            assert!(options(args.iter().map(std::ffi::OsString::from)).is_none(), "{args:?}");
        }
    }

    #[test]
    fn valid_scales_themes_and_paths_are_preserved() {
        use fast_ui::theme::{DARK, LIGHT};
        assert!(matches!(options(std::iter::empty()), Some((None, t, 1.0)) if t == LIGHT));
        for scale in ["0.5", "1.5", "4.0"] {
            let args = ["--theme", "dark", "--scale", scale, "--png", "圖 表.png"];
            let (path, theme, value) = options(args.into_iter().map(Into::into)).unwrap();
            assert_eq!(path.unwrap(), std::path::Path::new("圖 表.png"));
            assert_eq!(theme, DARK);
            assert_eq!(value, scale.parse::<f32>().unwrap());
        }
    }
}
