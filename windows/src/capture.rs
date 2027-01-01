use crate::{
    gpu::{Gpu, Layer},
    i18n::tr,
    mf,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use windows::{
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{E_POINTER, HWND, LPARAM, RECT},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Dxgi::IDXGIDevice,
            Gdi::*,
        },
        Media::MediaFoundation::*,
        System::WinRT::{Direct3D11::*, Graphics::Capture::IGraphicsCaptureItemInterop},
        UI::WindowsAndMessaging::*,
    },
    core::{BOOL, GUID, HRESULT, HSTRING, Interface, PCWSTR, Ref, factory, implement},
};

#[derive(Clone, Copy, PartialEq)]
pub enum Target {
    Display(usize),
    Window(usize, u32),
}
/// Suspended store apps, palettes and the desktop itself also have a title and
/// count as visible, but there is nothing to capture in them.
fn capturable(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        cloaked == 0
            && GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 == 0
            && hwnd != GetShellWindow()
    }
}

pub fn targets() -> Vec<(String, Target)> {
    type List = Vec<(String, Target)>;
    unsafe extern "system" fn display(m: HMONITOR, _: HDC, r: *mut RECT, arg: LPARAM) -> BOOL {
        unsafe {
            let out = &mut *(arg.0 as *mut List);
            let r = *r;
            let name = format!(
                "{} {}   ·   {} × {}",
                tr("Pantalla", "Screen"),
                out.len() + 1,
                r.right - r.left,
                r.bottom - r.top
            );
            out.push((name, Target::Display(m.0 as usize)));
        }
        true.into()
    }
    unsafe extern "system" fn window(hwnd: HWND, arg: LPARAM) -> BOOL {
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != std::process::id()
                && IsWindowVisible(hwnd).as_bool()
                && capturable(hwnd)
                && GetWindowTextLengthW(hwnd) > 0
            {
                let mut title = [0u16; 256];
                let n = GetWindowTextW(hwnd, &mut title);
                if n > 0 {
                    let name = String::from_utf16_lossy(&title[..n as usize]);
                    let out = &mut *(arg.0 as *mut List);
                    out.push((name, Target::Window(hwnd.0 as usize, pid)));
                }
            }
        }
        true.into()
    }
    let mut list = List::new();
    unsafe {
        let arg = LPARAM((&raw mut list) as isize);
        let _ = EnumDisplayMonitors(None, None, Some(display), arg);
        let _ = EnumWindows(Some(window), arg);
    }
    list
}

const PIXELS: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
/// What is being captured, to notice when it goes away. `GraphicsCaptureItem`
/// has an event for that, but it needs a message loop in this thread: without
/// one, the last picture would stay on air.
enum Origin {
    Window(HWND, u32),
    /// The name of the device. Windows can change the handles of every display
    /// when one of them is connected.
    Display([u16; 32]),
}
impl Origin {
    fn display(handle: HMONITOR) -> Result<Self> {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        ensure!(
            unsafe { GetMonitorInfoW(handle, (&raw mut info).cast()) }.as_bool(),
            "{}",
            tr("La pantalla ya no existe", "The display no longer exists")
        );
        Ok(Self::Display(info.szDevice))
    }
    fn exists(&self) -> bool {
        unsafe {
            match self {
                Self::Window(hwnd, owner) => {
                    let mut pid = 0;
                    GetWindowThreadProcessId(*hwnd, Some(&mut pid));
                    pid != 0 && pid == *owner
                }
                Self::Display(name) => {
                    let mut mode = DEVMODEW {
                        dmSize: size_of::<DEVMODEW>() as u16,
                        ..Default::default()
                    };
                    EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode).as_bool()
                }
            }
        }
    }
}

pub struct Screen {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    device: IDirect3DDevice,
    origin: Origin,
    checked: Instant,
    size: SizeInt32,
}

struct FrameLease(Direct3D11CaptureFrame);
impl Drop for FrameLease {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

impl Screen {
    pub fn start(gpu: &Gpu, target: Target, cursor: bool) -> Result<Self> {
        ensure!(
            GraphicsCaptureSession::IsSupported()?,
            "Windows Graphics Capture unavailable"
        );
        let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, _>()?;
        let (item, origin): (GraphicsCaptureItem, _) = unsafe {
            match target {
                Target::Window(handle, owner) => {
                    let hwnd = HWND(handle as _);
                    let origin = Origin::Window(hwnd, owner);
                    ensure!(
                        origin.exists(),
                        "{}",
                        tr("La ventana ya no existe", "The window no longer exists")
                    );
                    // Windows draws nothing in them: the preview would wait in vain.
                    ensure!(
                        !IsIconic(hwnd).as_bool(),
                        "{}",
                        tr(
                            "La ventana está minimizada. Restáurala para capturarla.",
                            "The window is minimized. Restore it to capture it."
                        )
                    );
                    (interop.CreateForWindow(hwnd)?, origin)
                }
                Target::Display(handle) => {
                    let handle = HMONITOR(handle as _);
                    let origin = Origin::display(handle)?;
                    (interop.CreateForMonitor(handle)?, origin)
                }
            }
        };
        let size = item.Size()?;
        ensure!(size.Width > 0 && size.Height > 0, "Empty capture area");
        let device: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&gpu.device.cast::<IDXGIDevice>()?)?.cast()? };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, PIXELS, 3, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        session.SetIsCursorCaptureEnabled(cursor)?;
        let capture = Self {
            session,
            pool,
            device,
            origin,
            checked: Instant::now(),
            size,
        };
        capture.session.StartCapture()?;
        Ok(capture)
    }
    pub fn update(&mut self, gpu: &Gpu, slot: &mut Option<Layer>) -> Result<bool> {
        if self.checked.elapsed() > Duration::from_millis(500) {
            self.checked = Instant::now();
            ensure!(
                self.origin.exists(),
                "{}",
                tr(
                    "Se ha cerrado la ventana o pantalla capturada",
                    "The captured window or display has closed"
                )
            );
        }
        let mut latest = None;
        for _ in 0..3 {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    latest = Some(FrameLease(frame));
                }
                Err(e) if e.code() == E_POINTER || e.code() == windows::core::Error::empty().code() => break,
                Err(e) => return Err(e.into()),
            }
        }
        let Some(frame) = latest else { return Ok(false) };
        let size = frame.0.ContentSize()?;
        if size.Width <= 0 || size.Height <= 0 {
            return Ok(false);
        }
        if size != self.size {
            drop(frame);
            self.pool.Recreate(&self.device, PIXELS, 3, size)?;
            self.size = size;
            return Ok(false);
        }
        let surface: IDirect3DDxgiInterfaceAccess = frame.0.Surface()?.cast()?;
        gpu.screen(slot, &unsafe { surface.GetInterface()? })?;
        Ok(true)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn string(a: &IMFAttributes, key: GUID) -> Result<String> {
    unsafe {
        let len = a.GetStringLength(&key)?;
        ensure!(len <= 4096, "Media Foundation string too long");
        let mut data = vec![0u16; len as usize + 1];
        let mut written = 0u32;
        a.GetString(&key, &mut data, Some(&mut written))?;
        let count = (written as usize).min(len as usize);
        Ok(String::from_utf16_lossy(&data[..count]))
    }
}
const LINK: GUID = MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK;
fn video_attributes() -> Result<IMFAttributes> {
    let attrs = mf::attributes()?;
    unsafe {
        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
    }
    Ok(attrs)
}
pub fn cameras() -> Result<Vec<(String, String)>> {
    let a = video_attributes()?;
    let devices = mf::enumerate(|out, n| unsafe { MFEnumDeviceSources(&a, out, n) })?;
    Ok(devices
        .iter()
        .filter_map(|d| {
            Some((
                string(d, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME).ok()?,
                string(d, LINK).ok()?,
            ))
        })
        .collect())
}

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
#[derive(Clone, Copy)]
struct Layout {
    size: (u32, u32),
    stride: i32,
}

#[cfg(test)]
fn unpack(sample: &IMFSample, layout: Layout) -> Result<Vec<u8>> {
    unpack_into(sample, layout, Vec::new())
}

fn unpack_into(sample: &IMFSample, layout: Layout, mut pixels: Vec<u8>) -> Result<Vec<u8>> {
    let (w, h) = layout.size;
    let row = w as usize * 4;
    pixels.clear();
    pixels.try_reserve_exact(row * h as usize)?;
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        if let Ok(two) = buffer.cast::<IMF2DBuffer2>() {
            let (mut scan, mut base, mut pitch, mut len) = (std::ptr::null_mut(), std::ptr::null_mut(), 0, 0);
            two.Lock2DSize(
                MF2DBuffer_LockFlags_Read,
                &mut scan,
                &mut pitch,
                &mut base,
                &mut len,
            )?;
            if scan.is_null() || base.is_null() || (pitch.unsigned_abs() as usize) < row {
                two.Unlock2D()?;
                bail!("Invalid RGB32 plane");
            }
            for y in 0..h {
                let p = scan.wrapping_offset(y as isize * pitch as isize);
                if (p as usize) < (base as usize)
                    || (p as usize).saturating_add(row) > (base as usize).saturating_add(len as usize)
                {
                    two.Unlock2D()?;
                    bail!("Camera returned a truncated frame");
                }
                pixels.extend_from_slice(std::slice::from_raw_parts(p, row));
            }
            two.Unlock2D()?;
        } else {
            mf::with_bytes(sample, |data| {
                let pitch = layout.stride.unsigned_abs() as usize;
                ensure!(
                    pitch >= row && data.len() >= pitch * (h as usize - 1) + row,
                    "Invalid RGB32 stride"
                );
                if layout.stride == row as i32 {
                    pixels.extend_from_slice(&data[..row * h as usize]);
                } else {
                    for y in 0..h {
                        let index = if layout.stride < 0 { h - 1 - y } else { y };
                        let start = index as usize * pitch;
                        pixels.extend_from_slice(&data[start..start + row]);
                    }
                }
                Ok(())
            })?;
        }
    }
    Ok(pixels)
}

enum Pixels {
    D3d(windows::core::AgileReference<IMFSample>),
    Cpu(Vec<u8>),
}
type Frame = Result<Option<Pixels>>;
#[implement(IMFSourceReaderCallback)]
struct Callback {
    frame: crossbeam_channel::Sender<Frame>,
    spare: crossbeam_channel::Receiver<Vec<u8>>,
    layout: Arc<std::sync::OnceLock<Layout>>,
}
impl IMFSourceReaderCallback_Impl for Callback_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        _: u32,
        flags: u32,
        _: i64,
        sample: Ref<IMFSample>,
    ) -> windows::core::Result<()> {
        let read = || -> Frame {
            status.ok()?;
            ensure!(
                flags
                    & (MF_SOURCE_READERF_ERROR.0
                        | MF_SOURCE_READERF_ENDOFSTREAM.0
                        | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) as u32
                    == 0,
                "{}",
                tr(
                    "La cámara se ha desconectado o ha cambiado de formato",
                    "The camera was disconnected or changed its format"
                )
            );
            let layout = self.layout.get().context("Camera layout")?;
            sample
                .as_ref()
                .map(|s| {
                    if unsafe { s.GetBufferByIndex(0)?.cast::<IMFDXGIBuffer>() }.is_ok()
                        && let Ok(reference) = windows::core::AgileReference::new(s)
                    {
                        return Ok(Pixels::D3d(reference));
                    }
                    unpack_into(s, *layout, self.spare.try_recv().unwrap_or_default()).map(Pixels::Cpu)
                })
                .transpose()
        };
        let _ = self.frame.try_send(read());
        Ok(())
    }
    fn OnFlush(&self, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnEvent(&self, _: u32, _: Ref<IMFMediaEvent>) -> windows::core::Result<()> {
        Ok(())
    }
}
// One owner is responsible for shutdown even when driver negotiation
// fails before Media Foundation can return a source reader.
struct CameraSource(IMFMediaSource);
impl Drop for CameraSource {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Shutdown();
        }
    }
}

pub struct Camera {
    reader: IMFSourceReader,
    _source: CameraSource,
    rx: crossbeam_channel::Receiver<Frame>,
    recycle: crossbeam_channel::Sender<Vec<u8>>,
    spare: crossbeam_channel::Receiver<Vec<u8>>,
    layout: Layout,
}
impl Camera {
    pub fn start(link: &str, gpu: &Gpu) -> Result<Self> {
        if !gpu.warp
            && let Ok(manager) = gpu.manager()
            && let Ok(camera) = Self::open(link, Some(&manager))
        {
            return Ok(camera);
        }
        Self::open(link, None)
    }
    fn open(link: &str, manager: Option<&IMFDXGIDeviceManager>) -> Result<Self> {
        unsafe {
            let attrs = video_attributes()?;
            attrs.SetString(&LINK, &HSTRING::from(link))?;
            let (tx, rx) = crossbeam_channel::bounded(1);
            let (recycle, spare) = crossbeam_channel::bounded(2);
            let layout = Arc::new(std::sync::OnceLock::new());
            let callback: IMFSourceReaderCallback = Callback {
                frame: tx,
                spare: spare.clone(),
                layout: layout.clone(),
            }
            .into();
            let options = mf::attributes()?;
            options.SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1)?;
            options.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &callback)?;
            options.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            if let Some(manager) = manager {
                options.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, manager)?;
                options.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            }
            let source = CameraSource(MFCreateDeviceSource(&attrs)?);
            let reader = MFCreateSourceReaderFromMediaSource(&source.0, &options)?;
            let rgb = mf::media_type(MFMediaType_Video, MFVideoFormat_RGB32)?;
            // Prefer a 720p source for PiP. Leave format negotiation to MF if not available.
            for i in 0..128 {
                let Ok(native) = reader.GetNativeMediaType(STREAM, i) else {
                    break;
                };
                if native.GetUINT64(&MF_MT_FRAME_SIZE).ok() == Some(mf::pack(1280, 720))
                    && native
                        .GetUINT64(&MF_MT_FRAME_RATE)
                        .is_ok_and(|v| v as u32 != 0 && (v >> 32) >= 30 * (v as u32 as u64))
                    && reader.SetCurrentMediaType(STREAM, None, &native).is_ok()
                {
                    break;
                }
            }
            reader.SetCurrentMediaType(STREAM, None, &rgb)?;
            let t = reader.GetCurrentMediaType(STREAM)?;
            let dim = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let size = ((dim >> 32) as u32, dim as u32);
            ensure!(
                (1..=8192).contains(&size.0) && (1..=8192).contains(&size.1),
                "Invalid camera resolution"
            );
            let stride = t
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|s| s as i32)
                .unwrap_or(-(size.0 as i32) * 4);
            let _ = layout.set(Layout { size, stride });
            let camera = Self {
                reader,
                _source: source,
                rx,
                recycle,
                spare,
                layout: Layout { size, stride },
            };
            camera.request()?;
            Ok(camera)
        }
    }
    fn request(&self) -> Result<()> {
        unsafe {
            self.reader.ReadSample(STREAM, 0, None, None, None, None)?;
        }
        Ok(())
    }
    pub fn update(&self, gpu: &Gpu, slot: &mut Option<Layer>) -> Result<bool> {
        if let Ok(result) = self.rx.try_recv() {
            let data = result?;
            self.request()?;
            if let Some(data) = data {
                match data {
                    Pixels::Cpu(data) => {
                        gpu.upload(slot, self.layout.size, &data)?;
                        let _ = self.recycle.try_send(data);
                    }
                    Pixels::D3d(surface) => {
                        let sample = surface.resolve()?;
                        if !gpu.camera_surface(slot, &sample, self.layout.size)? {
                            let data =
                                unpack_into(&sample, self.layout, self.spare.try_recv().unwrap_or_default())?;
                            gpu.upload(slot, self.layout.size, &data)?;
                            let _ = self.recycle.try_send(data);
                        }
                    }
                }
                return Ok(true);
            }
        }
        Ok(false)
    }
}
impl Drop for Camera {
    fn drop(&mut self) {
        unsafe {
            let _ = self.reader.Flush(STREAM);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_and_bottom_up_camera_frames() -> Result<()> {
        let _com = mf::Apartment::new()?;
        let _media = mf::Media::start()?;
        let layout = Layout {
            size: (2, 2),
            stride: 12,
        };
        let frame = mf::sample(&[
            1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 9, 10, 11, 12, 13, 14, 15, 16, 0, 0, 0, 0,
        ])?;
        assert_eq!(unpack(&frame, layout)?, (1..=16).collect::<Vec<_>>());
        assert_eq!(
            unpack(
                &frame,
                Layout {
                    stride: -12,
                    ..layout
                }
            )?,
            [9, 10, 11, 12, 13, 14, 15, 16, 1, 2, 3, 4, 5, 6, 7, 8]
        );
        assert!(unpack(&mf::sample(&[0; 19])?, layout).is_err());
        for bottom_up in [false, true] {
            unsafe {
                let buffer = MFCreate2DMediaBuffer(2, 2, MFVideoFormat_RGB32.data1, bottom_up)?;
                let two: IMF2DBuffer2 = buffer.cast()?;
                let mut start = std::ptr::null_mut();
                let mut pitch = 0;
                two.Lock2D(&mut start, &mut pitch)?;
                start.write_bytes(17, 8);
                start.offset(pitch as isize).write_bytes(72, 8);
                two.Unlock2D()?;
                let sample = MFCreateSample()?;
                sample.AddBuffer(&buffer)?;
                assert_eq!(unpack(&sample, layout)?, [[17; 8], [72; 8]].concat());
            }
        }
        Ok(())
    }

    /// The hosted VM is disposable. Never write desktop pixels to disk or
    /// start monitor capture in a developer's regular test suite.
    #[test]
    #[ignore = "GitHub-hosted desktop only"]
    fn hosted_display_frame() -> Result<()> {
        ensure!(
            std::env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted"),
            "Requires a hosted runner"
        );
        let _com = mf::Apartment::new()?;
        let _media = mf::Media::start()?;
        let gpu = Gpu::new(
            mf::Format {
                width: 1280,
                height: 720,
                fps: 30,
                kbps: 3000,
            },
            None,
            false,
        )?;
        let (_, target) = targets()
            .into_iter()
            .find(|(_, t)| matches!(t, Target::Display(_)))
            .context("No monitor")?;
        let mut screen = Screen::start(&gpu, target, true)?;
        let mut layer = None;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while !screen.update(&gpu, &mut layer)? {
            ensure!(std::time::Instant::now() < deadline, "No display frame");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(layer.is_some());
        gpu.compose(layer.as_ref(), None, 0)
    }
}
