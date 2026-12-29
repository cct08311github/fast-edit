//! Drawing into a bitmap in memory, and writing it as a PNG. Shared with the tests.
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::core::{Result, PCWSTR};
use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY, GENERIC_WRITE};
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

/// WIC takes both the stride and the byte count as unsigned 32-bit values.
pub(crate) fn pixel_size(w: u32, h: u32) -> Result<(u32, u32)> {
    let stride = w.checked_mul(4).ok_or(E_INVALIDARG)?;
    let bytes = stride.checked_mul(h).filter(|&n| n != 0).ok_or(E_INVALIDARG)?;
    Ok((stride, bytes))
}

/// A new bitmap of `size` pixels with what `draw` puts on it, on its own new device.
pub fn render((w, h): (u32, u32), dpi: f32, draw: impl FnOnce(&ID2D1RenderTarget)) -> Result<IWICBitmap> {
    pixel_size(w, h)?;
    if !dpi.is_finite() || dpi <= 0.0 {
        return Err(E_INVALIDARG.into());
    }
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
    // SAFETY: both output variables outlive the call.
    unsafe { bitmap.GetSize(&mut w, &mut h)? };
    let (stride, bytes) = pixel_size(w, h)?;
    let mut all = Vec::new();
    all.try_reserve_exact(bytes as usize).map_err(|_| E_OUTOFMEMORY)?;
    all.resize(bytes as usize, 0);
    // SAFETY: the checked stride times the bitmap height is exactly the buffer length.
    unsafe { bitmap.CopyPixels(std::ptr::null(), stride, &mut all)? };
    Ok((all, stride as usize))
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
