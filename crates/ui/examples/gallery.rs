//! Every widget on screen, or written to a PNG:
//! `gallery [--theme light|dark|contrast] [--scale 1.5] [--png out.png]`
#[cfg(windows)]
#[path = "gallery/offscreen.rs"]
mod offscreen;
#[cfg(windows)]
#[path = "gallery/scene.rs"]
mod scene;
#[cfg(windows)]
#[path = "gallery/typing.rs"]
mod typing;
#[cfg(windows)]
#[path = "gallery/window.rs"]
mod window;

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use fast_ui::paint::{Painter, Shape};
    use fast_ui::theme::{Theme, DARK, LIGHT};
    use std::path::PathBuf;

    let mut args = std::env::args_os().skip(1);
    let (mut png, mut theme, mut scale) = (None, LIGHT, 1.0f32);
    while let Some(a) = args.next() {
        let value = args.next().unwrap_or_default();
        match (a.to_str(), value.to_str()) {
            (Some("--png"), _) => png = Some(PathBuf::from(&value)),
            (Some("--theme"), Some("dark")) => theme = DARK,
            (Some("--theme"), Some("light")) => theme = LIGHT,
            (Some("--theme"), Some("contrast")) => theme = Theme::high_contrast(scene::contrast_colors()),
            (Some("--scale"), Some(s)) => scale = s.parse().ok().filter(|s| (0.5..=4.0).contains(s)).unwrap_or(1.0),
            _ => panic!("usage: gallery [--theme light|dark|contrast] [--scale 1.5] [--png out.png]"),
        }
    }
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
