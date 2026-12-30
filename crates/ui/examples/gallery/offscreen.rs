//! Drawing into a bitmap in memory, and writing it as a PNG. Shared with the tests.
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::core::Result;
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, HANDLE};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Storage::FileSystem::{
    FileDispositionInfo, FileStandardInfo, GetFileInformationByHandleEx, SetFileInformationByHandle, DELETE,
    FILE_DISPOSITION_INFO, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_STANDARD_INFO,
};
use windows::Win32::System::Com::{
    StructuredStorage::CreateStreamOnHGlobal, CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED, STREAM_SEEK_END, STREAM_SEEK_SET,
};

/// Needed once on each thread before the rest.
pub fn com() -> Result<()> {
    // SAFETY: no pointers.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()
}

pub(crate) fn wic() -> Result<IWICImagingFactory> {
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

/// Exclude device names and alternate streams of an existing file.
pub(crate) fn output_path(path: &Path) -> Result<std::path::PathBuf> {
    use std::path::{Component, Prefix};
    let path = std::path::absolute(path)?;
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else { return Err(E_INVALIDARG.into()) };
    match prefix.kind() {
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {}
        Prefix::UNC(_, share) | Prefix::VerbatimUNC(_, share)
            if !share.eq_ignore_ascii_case("pipe") && !share.eq_ignore_ascii_case("mailslot") => {}
        _ => return Err(E_INVALIDARG.into()),
    }
    if parts.any(|c| c.as_os_str().as_encoded_bytes().contains(&b':')) {
        return Err(E_INVALIDARG.into());
    }
    Ok(path)
}

/// Always change the original handle, never a replacement at the same path.
pub(crate) fn disposition(file: &File, delete: bool) -> Result<()> {
    let handle = HANDLE(file.as_raw_handle());
    let mark = FILE_DISPOSITION_INFO { DeleteFile: delete };
    // SAFETY: the file and both fixed-size buffers live through the calls.
    unsafe {
        SetFileInformationByHandle(handle, FileDispositionInfo, std::ptr::from_ref(&mark).cast(), size_of_val(&mark) as u32)?;
        if !delete {
            let mut info = FILE_STANDARD_INFO::default();
            GetFileInformationByHandleEx(handle, FileStandardInfo, std::ptr::from_mut(&mut info).cast(), size_of_val(&info) as u32)?;
            if info.DeletePending {
                return Err(E_FAIL.into());
            }
        }
    }
    Ok(())
}

/// An interrupted write should remove only the file being created.
pub(crate) fn publish(path: &Path, write: impl FnOnce(&mut File) -> Result<()>) -> Result<File> {
    publish_with(path, write, disposition)
}

pub(crate) fn publish_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> Result<()>,
    mut mark: impl FnMut(&File, bool) -> Result<()>,
) -> Result<File> {
    let mut file = OpenOptions::new().create_new(true).write(true).share_mode(0)
        .access_mode((FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE).0).open(output_path(path)?)?;
    // Before this succeeds a failure can leave a new, empty file. Never reopen
    // its path to delete it: another file may already have taken its place.
    mark(&file, true).map_err(|error| {
        let message = format!("無法設定刪除標記，可能留下空檔，請改用新檔名再試。{error}");
        windows::core::Error::new(error.code(), message)
    })?;
    write(&mut file)?;
    file.sync_all()?;
    mark(&file, false)?;
    Ok(file)
}

/// Finish the PNG in memory before creating the destination.
pub fn save(bitmap: &IWICBitmap, path: &Path) -> Result<File> {
    // SAFETY: the stream owns its allocation and outlives the encoder.
    let stream = unsafe { CreateStreamOnHGlobal(Default::default(), true)? };
    // SAFETY: every pointer is to a value that outlives its call.
    unsafe {
        let wic = wic()?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let (mut frame, mut options) = (None, None);
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.ok_or(E_FAIL)?;
        frame.Initialize(options.as_ref())?;
        let (mut w, mut h) = (0, 0);
        bitmap.GetSize(&mut w, &mut h)?;
        frame.SetSize(w, h)?;
        let mut format = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut format)?;
        let source = WICConvertBitmapSource(&format, bitmap)?;
        frame.WriteSource(&source, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
    }
    let mut remaining = 0;
    // SAFETY: the output is a live u64 and both seeks are on our stream.
    unsafe {
        stream.Seek(0, STREAM_SEEK_END, Some(&mut remaining))?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
    }
    if remaining == 0 {
        return Err(E_FAIL.into());
    }
    publish(path, |file| {
        let mut buffer = [0u8; 16 * 1024];
        while remaining > 0 {
            let wanted = remaining.min(buffer.len() as u64) as u32;
            let mut read = 0;
            // SAFETY: wanted is bounded by the writable buffer and read is live.
            unsafe { stream.Read(buffer.as_mut_ptr().cast(), wanted, Some(&mut read)) }.ok()?;
            if read == 0 || read > wanted {
                return Err(E_FAIL.into());
            }
            file.write_all(&buffer[..read as usize])?;
            remaining -= u64::from(read);
        }
        Ok(())
    })
}
