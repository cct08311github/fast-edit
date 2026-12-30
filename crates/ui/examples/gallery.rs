//! Every widget on screen, or written to a PNG:
//! `gallery [--theme light|dark] [--png out.png [--scale 0.5..4]]`
#[cfg(any(windows, test))]
#[path = "gallery/interaction.rs"]
mod interaction;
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

    let (mut png, mut theme, mut scale) = (None, LIGHT, None);
    while let Some(a) = args.next() {
        let value = args.next()?;
        match (a.to_str(), value.to_str()) {
            (Some("--png"), _) if !value.is_empty() && !value.as_encoded_bytes().starts_with(b"--") => {
                png = Some(PathBuf::from(value));
            }
            (Some("--theme"), Some("dark")) => theme = DARK,
            (Some("--theme"), Some("light")) => theme = LIGHT,
            (Some("--scale"), Some(s)) => scale = Some(s.parse().ok().filter(|s| (0.5..=4.0).contains(s))?),
            _ => return None,
        }
    }
    if png.is_none() && scale.is_some() {
        return None;
    }
    Some((png, theme, scale.unwrap_or(1.0)))
}

#[cfg(windows)]
fn prepare_output(path: &std::path::Path) -> windows::core::Result<()> {
    let path = offscreen::output_path(path)?;
    if let Some(folder) = path.parent().filter(|f| !f.as_os_str().is_empty()) {
        std::fs::create_dir_all(folder)?;
    }
    Ok(())
}

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use fast_ui::paint::{Painter, Shape};

    let Some((png, theme, scale)) = options(std::env::args_os().skip(1)) else {
        eprintln!("usage: gallery [--theme light|dark] [--png out.png [--scale 0.5..4]]");
        std::process::exit(2);
    };
    let Some(path) = png else { return window::run(theme) };

    offscreen::com()?;
    let renderer = fast_ui::d2d::Renderer::new()?;
    let mut p = Painter::new(theme, scale, &renderer);
    let (w, h) = scene::sheet(&mut p);
    let shapes: Vec<Shape> = p.finish();
    let size = ((w * scale).ceil() as u32, (h * scale).ceil() as u32);
    let mut drawn = None;
    let image = offscreen::render(size, 96.0 * scale, |t| drawn = Some(renderer.draw(t, &shapes)))?;
    drawn.ok_or(windows::Win32::Foundation::E_FAIL)??;
    prepare_output(&path)?;
    offscreen::save(&image, &path).map(drop)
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
    #[cfg(windows)]
    fn an_output_parent_that_is_a_file_preserves_the_os_error() {
        let file = std::env::current_exe().unwrap();
        let cause = std::fs::create_dir_all(&file).unwrap_err();
        assert!(cause.raw_os_error().is_some());
        let error = prepare_output(&file.join("out.png")).unwrap_err();
        assert_eq!(error.code(), windows::core::Error::from(cause).code());
    }

    #[test]
    fn window_scale_comes_from_the_display_only() {
        for scale in ["1", "1.5"] {
            let args = ["--theme", "dark", "--scale", scale];
            assert!(options(args.into_iter().map(Into::into)).is_none());
        }
        for scale in ["0", "abc", "5.0", "inf", "NaN"] {
            let args = ["--png", "out.png", "--scale", scale];
            assert!(options(args.into_iter().map(Into::into)).is_none());
        }
        let args = ["--png", "out.png", "--scale", "1.5"];
        assert!(matches!(options(args.into_iter().map(Into::into)), Some((Some(_), _, 1.5))));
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
