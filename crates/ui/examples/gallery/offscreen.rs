//! Drawing into a bitmap in memory, and writing it as a PNG. Shared with the tests.
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::core::{Result, PCWSTR};
use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

/// Needed once on each thread before the rest.
pub fn com() -> Result<()> {
    // SAFETY: no pointers.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()
}

fn wic() -> Result<IWICImagingFactory> {
    // SAFETY: a plain COM call.
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

/// A new bitmap of `size` pixels with what `draw` puts on it, on its own new device.
pub fn render((w, h): (u32, u32), dpi: f32, draw: impl FnOnce(&ID2D1RenderTarget)) -> Result<IWICBitmap> {
    // SAFETY: plain COM calls with valid arguments.
    unsafe {
        let bitmap = wic()?.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let kind = D2D1_RENDER_TARGET_PROPERTIES { dpiX: dpi, dpiY: dpi, ..Default::default() };
        let target = d2d.CreateWicBitmapRenderTarget(&bitmap, &kind)?;
        target.BeginDraw();
        draw(&target);
        target.EndDraw(None, None)?;
        Ok(bitmap)
    }
}

/// The pixels, four bytes each as blue, green, red, alpha.
#[allow(dead_code)]
pub fn pixels(bitmap: &IWICBitmap) -> Result<(Vec<u8>, usize)> {
    let (mut w, mut h) = (0, 0);
    // SAFETY: the buffer is as large as the stride and height say.
    unsafe {
        bitmap.GetSize(&mut w, &mut h)?;
        let mut all = vec![0; (w * h * 4) as usize];
        bitmap.CopyPixels(std::ptr::null(), w * 4, &mut all)?;
        Ok((all, w as usize * 4))
    }
}

/// Writes the bitmap as a PNG file.
#[allow(dead_code)]
pub fn save(bitmap: &IWICBitmap, path: &Path) -> Result<()> {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: every pointer is to a value that outlives its call.
    unsafe {
        let wic = wic()?;
        let stream = wic.CreateStream()?;
        stream.InitializeFromFilename(PCWSTR(name.as_ptr()), GENERIC_WRITE.0)?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let (mut frame, mut options) = (None, None);
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.ok_or(windows::Win32::Foundation::E_FAIL)?;
        frame.Initialize(options.as_ref())?;
        let (mut w, mut h) = (0, 0);
        bitmap.GetSize(&mut w, &mut h)?;
        frame.SetSize(w, h)?;
        let mut format = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut format)?;
        frame.WriteSource(bitmap, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()
    }
}
