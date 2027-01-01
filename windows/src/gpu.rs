//! One immediate context. Screen, composed canvas and preview stay on the GPU.
//! Only the software encoder uses staging textures.
use crate::{
    encoder::{Codec, Sample},
    mf::{self, Format, Transform},
};
use anyhow::{Context, Result, ensure};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    ptr,
};
use windows::{
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct3D::{Fxc::D3DCompile, *},
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        Media::MediaFoundation::*,
        UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, IsIconic, IsWindowVisible},
    },
    core::{Interface, PCSTR, s},
};

fn shader(entry: PCSTR, profile: PCSTR) -> Result<Vec<u8>> {
    const SOURCE: &[u8] = include_bytes!("scene.hlsl");
    unsafe {
        let (mut code, mut diagnostics) = (None, None);
        let result = D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            None,
            None,
            None,
            entry,
            profile,
            0,
            0,
            &mut code,
            Some(&mut diagnostics),
        );
        let read = |b: ID3DBlob| {
            let ptr = b.GetBufferPointer().cast::<u8>();
            let len = b.GetBufferSize();
            if ptr.is_null() || len == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(ptr, len).to_vec()
            }
        };
        result.with_context(|| {
            diagnostics
                .map(|b| String::from_utf8_lossy(&read(b)).into_owned())
                .unwrap_or_default()
        })?;
        Ok(read(code.context("No compiled shader")?))
    }
}
const BGRA: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
const ONE: DXGI_SAMPLE_DESC = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };

#[derive(Clone)]
pub struct Layer {
    texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    size: (u32, u32),
    format: DXGI_FORMAT,
}
pub struct Gpu {
    pub device: ID3D11Device,
    context: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    copy: ID3D11PixelShader,
    y: ID3D11PixelShader,
    uv: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    pub format: Format,
    canvas: Layer,
    target: ID3D11RenderTargetView,
    direct: RefCell<Option<Layer>>,
    generation: Cell<u64>,
    #[cfg(test)]
    pub conversions: Cell<u64>,
    preview: Option<Preview>,
    pub warp: bool,
    pub adapter: String,
}
struct Preview {
    swap: IDXGISwapChain1,
    back: ID3D11Texture2D,
    window: HWND,
    root: HWND,
    pending: Cell<bool>,
}

fn texture(
    device: &ID3D11Device,
    size: (u32, u32),
    format: DXGI_FORMAT,
    bind: u32,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.0,
        Height: size.1,
        Format: format,
        ArraySize: 1,
        MipLevels: 1,
        SampleDesc: ONE,
        BindFlags: bind,
        Usage: if bind == 0 {
            D3D11_USAGE_STAGING
        } else {
            D3D11_USAGE_DEFAULT
        },
        CPUAccessFlags: if bind == 0 {
            D3D11_CPU_ACCESS_READ.0 as _
        } else {
            0
        },
        ..Default::default()
    };
    let mut tex = None;
    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut tex))?;
    }
    tex.context("CreateTexture2D")
}
fn target(
    device: &ID3D11Device,
    tex: &ID3D11Texture2D,
    format: DXGI_FORMAT,
) -> Result<ID3D11RenderTargetView> {
    let desc = D3D11_RENDER_TARGET_VIEW_DESC {
        Format: format,
        ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
        ..Default::default()
    };
    let mut view = None;
    unsafe {
        device.CreateRenderTargetView(tex, Some(&desc), Some(&mut view))?;
    }
    view.context("CreateRenderTargetView")
}
impl Layer {
    fn new(device: &ID3D11Device, size: (u32, u32)) -> Result<Self> {
        Self::with_format(device, size, BGRA)
    }
    fn with_format(device: &ID3D11Device, size: (u32, u32), format: DXGI_FORMAT) -> Result<Self> {
        let texture = texture(
            device,
            size,
            format,
            (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as _,
        )?;
        let mut view = None;
        unsafe {
            device.CreateShaderResourceView(&texture, None, Some(&mut view))?;
        }
        Ok(Self {
            texture,
            view: view.context("CreateShaderResourceView")?,
            size,
            format,
        })
    }
}
fn viewport(x: f32, y: f32, width: f32, height: f32) -> D3D11_VIEWPORT {
    D3D11_VIEWPORT {
        TopLeftX: x,
        TopLeftY: y,
        Width: width,
        Height: height,
        MinDepth: 0.,
        MaxDepth: 1.,
    }
}
fn fit((w, h): (u32, u32), width: f32, height: f32) -> D3D11_VIEWPORT {
    let scale = (width / w as f32).min(height / h as f32);
    let (a, b) = (w as f32 * scale, h as f32 * scale);
    viewport((width - a) * 0.5, (height - b) * 0.5, a, b)
}

impl Gpu {
    pub fn new(format: Format, hwnd: Option<HWND>, software: bool) -> Result<Self> {
        unsafe {
            let (mut dev, mut ctx) = (None, None);
            let mut create = |driver| {
                D3D11CreateDevice(
                    None,
                    driver,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&[D3D_FEATURE_LEVEL_11_0]),
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    Some(&mut ctx),
                )
            };
            let warp = software || create(D3D_DRIVER_TYPE_HARDWARE).is_err();
            if warp {
                create(D3D_DRIVER_TYPE_WARP)?;
            }
            let device = dev.context("D3D11 device")?;
            let context = ctx.context("D3D11 context")?;
            // A VM can report a successful HARDWARE device backed by Basic Render.
            let desc = device
                .cast::<IDXGIDevice>()?
                .GetAdapter()?
                .cast::<IDXGIAdapter1>()?
                .GetDesc1()?;
            let warp = warp
                || desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0
                || (desc.VendorId, desc.DeviceId) == (0x1414, 0x008c);
            let name = desc.Description.split(|ch| *ch == 0).next().unwrap_or_default();
            let adapter = format!(
                "{} ({:04x}:{:04x})",
                String::from_utf16_lossy(name),
                desc.VendorId,
                desc.DeviceId
            );
            let _ = context.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let (mut vs, mut sampler) = (None, None);
            device.CreateVertexShader(&shader(s!("vertexMain"), s!("vs_5_0"))?, None, Some(&mut vs))?;
            let pixel = |name| -> Result<_> {
                let mut ps = None;
                device.CreatePixelShader(&shader(name, s!("ps_5_0"))?, None, Some(&mut ps))?;
                ps.context("pixel shader")
            };
            let (copy, y, uv) = (pixel(s!("copyColor"))?, pixel(s!("luma"))?, pixel(s!("chroma"))?);
            let desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxAnisotropy: 1,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            device.CreateSamplerState(&desc, Some(&mut sampler))?;
            let canvas = Layer::new(&device, (format.width, format.height))?;
            let target = target(&device, &canvas.texture, BGRA)?;
            let preview = if let Some(window) = hwnd {
                let factory: IDXGIFactory2 = device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
                let desc = DXGI_SWAP_CHAIN_DESC1 {
                    Width: format.width,
                    Height: format.height,
                    Format: BGRA,
                    SampleDesc: ONE,
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    Scaling: DXGI_SCALING_STRETCH,
                    ..Default::default()
                };
                let swap = factory.CreateSwapChainForHwnd(&device, window, &desc, None, None)?;
                Some(Preview {
                    back: swap.GetBuffer(0)?,
                    swap,
                    window,
                    root: GetAncestor(window, GA_ROOT),
                    pending: Cell::new(false),
                })
            } else {
                None
            };
            Ok(Self {
                device,
                context,
                vs: vs.context("vertex shader")?,
                copy,
                y,
                uv,
                sampler: sampler.context("sampler")?,
                format,
                canvas,
                target,
                direct: RefCell::new(None),
                generation: Cell::new(0),
                #[cfg(test)]
                conversions: Cell::new(0),
                preview,
                warp,
                adapter,
            })
        }
    }

    fn draw(
        &self,
        source: &Layer,
        dest: &ID3D11RenderTargetView,
        rect: D3D11_VIEWPORT,
        ps: &ID3D11PixelShader,
    ) {
        unsafe {
            let c = &self.context;
            c.OMSetRenderTargets(Some(&[Some(dest.clone())]), None);
            c.RSSetViewports(Some(&[rect]));
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.vs, None);
            c.PSSetShader(ps, None);
            c.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            c.PSSetShaderResources(0, Some(&[Some(source.view.clone())]));
            c.Draw(3, 0);
            c.PSSetShaderResources(0, Some(&[None]));
            c.OMSetRenderTargets(None, None);
        }
    }
    fn layer<'a>(&self, slot: &'a mut Option<Layer>, size: (u32, u32)) -> Result<&'a Layer> {
        if slot.as_ref().is_none_or(|l| l.size != size || l.format != BGRA) {
            *slot = Some(Layer::new(&self.device, size)?);
        }
        Ok(slot.as_ref().unwrap())
    }
    pub fn screen(&self, slot: &mut Option<Layer>, source: &ID3D11Texture2D) -> Result<()> {
        unsafe {
            let mut desc = Default::default();
            source.GetDesc(&mut desc);
            let dest = self.layer(slot, (desc.Width, desc.Height))?;
            self.context.CopyResource(&dest.texture, source);
        }
        Ok(())
    }
    pub fn manager(&self) -> Result<IMFDXGIDeviceManager> {
        unsafe {
            let mut manager = None;
            let mut token = 0;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.context("DXGI manager")?;
            manager.ResetDevice(&self.device, token)?;
            Ok(manager)
        }
    }
    pub fn camera_surface(
        &self,
        slot: &mut Option<Layer>,
        sample: &IMFSample,
        size: (u32, u32),
    ) -> Result<bool> {
        unsafe {
            let Ok(surface) = sample.GetBufferByIndex(0)?.cast::<IMFDXGIBuffer>() else {
                return Ok(false);
            };
            let mut ptr = ptr::null_mut();
            surface.GetResource(&ID3D11Texture2D::IID, &mut ptr)?;
            ensure!(!ptr.is_null(), "Null D3D11 camera texture");
            let source = ID3D11Texture2D::from_raw(ptr);
            let mut desc = Default::default();
            source.GetDesc(&mut desc);
            if source.GetDevice()? != self.device
                || !matches!(desc.Format, BGRA | DXGI_FORMAT_B8G8R8X8_UNORM)
                || desc.Width < size.0
                || desc.Height < size.1
            {
                return Ok(false);
            }
            if slot
                .as_ref()
                .is_none_or(|l| l.size != size || l.format != desc.Format)
            {
                *slot = Some(Layer::with_format(&self.device, size, desc.Format)?);
            }
            let region = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: size.0,
                bottom: size.1,
                back: 1,
            };
            self.context.CopySubresourceRegion(
                &slot.as_ref().unwrap().texture,
                0,
                0,
                0,
                0,
                &source,
                surface.GetSubresourceIndex()?,
                Some(&region),
            );
            Ok(true)
        }
    }
    pub fn upload(&self, slot: &mut Option<Layer>, size: (u32, u32), pixels: &[u8]) -> Result<()> {
        let expected = (size.0 as usize)
            .checked_mul(size.1 as usize)
            .and_then(|n| n.checked_mul(4))
            .context("Camera frame dimensions overflow")?;
        let pitch = size.0.checked_mul(4).context("Camera row pitch overflow")?;
        ensure!(pixels.len() == expected, "Invalid camera buffer");
        let layer = self.layer(slot, size)?;
        unsafe {
            self.context
                .UpdateSubresource(&layer.texture, 0, None, pixels.as_ptr().cast(), pitch, 0);
        }
        Ok(())
    }
    pub fn compose(&self, screen: Option<&Layer>, camera: Option<&Layer>, corner: usize) -> Result<()> {
        let (w, h) = (self.format.width as f32, self.format.height as f32);
        // The source is already an owned D3D texture. If there is no overlay,
        // the encoder and preview can read it directly at native resolution.
        let primary = screen.or(camera);
        let native = primary.filter(|l| l.size == self.canvas.size && l.format == BGRA);
        if let Some(layer) = native.filter(|_| screen.is_none() || camera.is_none()) {
            let mut active = self.direct.borrow_mut();
            if active.as_ref().is_none_or(|a| a.texture != layer.texture) {
                *active = Some(layer.clone());
            }
        } else {
            self.direct.take();
            if let Some(layer) = native {
                unsafe { self.context.CopyResource(&self.canvas.texture, &layer.texture) };
            } else {
                let rect = primary.map(|l| fit(l.size, w, h));
                if rect.is_none_or(|r| r.Width < w || r.Height < h) {
                    unsafe {
                        self.context
                            .ClearRenderTargetView(&self.target, &[0.018, 0.022, 0.035, 1.]);
                    }
                }
                if let (Some(layer), Some(rect)) = (primary, rect) {
                    self.draw(layer, &self.target, rect, &self.copy);
                }
            }
        }
        if let (Some(_), Some(layer)) = (screen, camera) {
            return self.refresh_overlay(layer, corner);
        }
        self.changed()
    }

    /// The opaque camera replaces exactly its previous rectangle. Sources
    /// forces a full composition if the base layer, corner or device changes.
    pub fn refresh_overlay(&self, layer: &Layer, corner: usize) -> Result<()> {
        debug_assert!(self.direct.borrow().is_none());
        let (w, h) = (self.format.width as f32, self.format.height as f32);
        let mut rect = fit(layer.size, w, h);
        rect.Width *= 0.26;
        rect.Height *= 0.26;
        let gap = h * 0.035;
        rect.TopLeftX = if corner.is_multiple_of(2) {
            w - rect.Width - gap
        } else {
            gap
        };
        rect.TopLeftY = if corner < 2 { h - rect.Height - gap } else { gap };
        self.draw(layer, &self.target, rect, &self.copy);
        self.changed()
    }

    fn changed(&self) -> Result<()> {
        self.generation.set(self.generation.get().wrapping_add(1));
        if let Some(preview) = &self.preview {
            preview.pending.set(true);
            self.present()?;
        }
        Ok(())
    }

    pub fn present(&self) -> Result<()> {
        let Some(p) = &self.preview else { return Ok(()) };
        unsafe {
            if !p.pending.get() || !IsWindowVisible(p.window).as_bool() || IsIconic(p.root).as_bool() {
                return Ok(());
            }
            let direct = self.direct.borrow();
            self.context
                .CopyResource(&p.back, &direct.as_ref().unwrap_or(&self.canvas).texture);
            let result = p.swap.Present(0, DXGI_PRESENT_DO_NOT_WAIT);
            if result != DXGI_ERROR_WAS_STILL_DRAWING {
                result.ok()?;
                p.pending.set(false);
            }
        }
        Ok(())
    }
    fn convert(&self, y: &ID3D11RenderTargetView, uv: &ID3D11RenderTargetView) {
        #[cfg(test)]
        self.conversions.set(self.conversions.get() + 1);
        let (w, h) = (self.format.width as f32, self.format.height as f32);
        let direct = self.direct.borrow();
        let source = direct.as_ref().unwrap_or(&self.canvas);
        self.draw(source, y, viewport(0., 0., w, h), &self.y);
        self.draw(source, uv, viewport(0., 0., w / 2., h / 2.), &self.uv);
    }
}

struct Plane {
    gpu: ID3D11Texture2D,
    cpu: ID3D11Texture2D,
    view: ID3D11RenderTargetView,
    rows: u32,
}
/// Keep mapped resources tied to their immediate context, including on errors.
struct ReadMap<'a> {
    context: &'a ID3D11DeviceContext,
    texture: &'a ID3D11Texture2D,
    data: D3D11_MAPPED_SUBRESOURCE,
}
impl<'a> ReadMap<'a> {
    fn new(context: &'a ID3D11DeviceContext, texture: &'a ID3D11Texture2D) -> Result<Self> {
        let mut data = Default::default();
        unsafe { context.Map(texture, 0, D3D11_MAP_READ, 0, Some(&mut data))? };
        Ok(Self {
            context,
            texture,
            data,
        })
    }

    // Expose one contiguous block when possible, otherwise only the visible
    // bytes in each row. Padding need not have been initialized by the driver.
    fn blocks(&self, width: usize, height: usize) -> Result<impl ExactSizeIterator<Item = &[u8]>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { self.texture.GetDesc(&mut desc) };
        let (w, h) = (desc.Width as usize, desc.Height as usize);
        let shape = match desc.Format {
            BGRA => (w * 4, h),
            DXGI_FORMAT_R8_UNORM => (w, h),
            DXGI_FORMAT_R8G8_UNORM => (w * 2, h),
            DXGI_FORMAT_NV12 if h.is_multiple_of(2) => (w, h + h / 2),
            _ => anyhow::bail!("Unsupported D3D readback format"),
        };
        ensure!(
            shape == (width, height) && width != 0,
            "Invalid D3D readback dimensions"
        );
        let pitch = self.data.RowPitch as usize;
        ensure!(
            pitch >= width && height > 0 && !self.data.pData.is_null(),
            "Invalid D3D row pitch"
        );
        let len = (height - 1)
            .checked_mul(pitch)
            .and_then(|n| n.checked_add(width))
            .filter(|&n| n <= isize::MAX as usize)
            .context("D3D texture too large")?;
        let (count, size) = if pitch == width { (1, len) } else { (height, width) };
        let data = self.data.pData.cast::<u8>();
        // The descriptor bounds every row of subresource zero. The lifetime
        // of each slice is tied to this mapping, including on early return.
        Ok((0..count).map(move |row| unsafe { std::slice::from_raw_parts(data.add(row * pitch), size) }))
    }

    fn packed(&self, width: usize, height: usize) -> Result<Cow<'_, [u8]>> {
        let mut blocks = self.blocks(width, height)?;
        if blocks.len() == 1 {
            return Ok(Cow::Borrowed(blocks.next().unwrap()));
        }
        let mut bytes = Vec::with_capacity(width * height);
        for row in blocks {
            bytes.extend_from_slice(row);
        }
        Ok(Cow::Owned(bytes))
    }
}
impl Drop for ReadMap<'_> {
    fn drop(&mut self) {
        unsafe { self.context.Unmap(self.texture, 0) };
    }
}

impl Plane {
    fn new(device: &ID3D11Device, size: (u32, u32), format: DXGI_FORMAT) -> Result<Self> {
        let gpu = texture(device, size, format, D3D11_BIND_RENDER_TARGET.0 as _)?;
        let cpu = texture(device, size, format, 0)?;
        let view = target(device, &gpu, format)?;
        Ok(Self {
            gpu,
            cpu,
            view,
            rows: size.1,
        })
    }
    fn read(
        &self,
        context: &ID3D11DeviceContext,
        width: usize,
        data: &mut [std::mem::MaybeUninit<u8>],
    ) -> Result<()> {
        ensure!(data.len() == width * self.rows as usize, "Invalid NV12 plane");
        let map = ReadMap::new(context, &self.cpu)?;
        let blocks = map.blocks(width, self.rows as usize)?;
        let size = data.len() / blocks.len();
        for (out, source) in data.chunks_exact_mut(size).zip(blocks) {
            out.write_copy_of_slice(source);
        }
        Ok(())
    }
}

pub struct Video {
    pub codec: Codec,
    pub fallback_reason: Option<String>,
    path: Input,
}
enum Input {
    Hardware(
        IMFVideoSampleAllocatorEx,
        IMFDXGIDeviceManager,
        Vec<Views>,
        StaticSurface,
    ),
    Software(Readback, Option<u64>),
}
enum Readback {
    Shaders(Plane, Plane),
    Warp(ID3D11Texture2D),
}
impl Readback {
    fn sample(&self, gpu: &Gpu) -> Result<mf::SystemBuffer> {
        let (width, height) = gpu.canvas.size;
        let pixels = (width * height) as usize;
        match self {
            Self::Shaders(y, uv) => {
                gpu.convert(&y.view, &uv.view);
                unsafe {
                    gpu.context.CopyResource(&y.cpu, &y.gpu);
                    gpu.context.CopyResource(&uv.cpu, &uv.gpu);
                }
                mf::system_buffer(pixels * 3 / 2, |data| {
                    let (luma, chroma) = data.split_at_mut(pixels);
                    y.read(&gpu.context, width as usize, luma)?;
                    uv.read(&gpu.context, width as usize, chroma)?;
                    // Both checked plane reads filled every row, with the
                    // final row ending exactly at the end of the allocation.
                    Ok(unsafe { data.assume_init_mut() })
                })
            }
            Self::Warp(staging) => {
                // WARP stores the D3D surface in system memory. One SIMD pass
                // avoids rasterising two further full planes on the CPU.
                #[cfg(test)]
                gpu.conversions.set(gpu.conversions.get() + 1);
                let direct = gpu.direct.borrow();
                let source = direct.as_ref().unwrap_or(&gpu.canvas);
                unsafe { gpu.context.CopyResource(staging, &source.texture) };
                let map = ReadMap::new(&gpu.context, staging)?;
                let bgra = map.packed(width as usize * 4, height as usize)?;
                mf::system_buffer(pixels * 3 / 2, |data| {
                    data.fill(std::mem::MaybeUninit::new(0));
                    // The converter requires initialised output slices.
                    let initialized = unsafe { data.assume_init_mut() };
                    let (y, uv) = initialized.split_at_mut(pixels);
                    let mut nv12 = yuv::YuvBiPlanarImageMut {
                        y_plane: yuv::BufferStoreMut::Borrowed(y),
                        y_stride: width,
                        uv_plane: yuv::BufferStoreMut::Borrowed(uv),
                        uv_stride: width,
                        width,
                        height,
                    };
                    yuv::bgra_to_yuv_nv12(
                        &mut nv12,
                        &bgra,
                        width * 4,
                        yuv::YuvRange::Limited,
                        yuv::YuvStandardMatrix::Bt709,
                        yuv::YuvConversionMode::Balanced,
                    )?;
                    Ok(initialized)
                })
            }
        }
    }
}
struct Views {
    texture: ID3D11Texture2D,
    y: ID3D11RenderTargetView,
    uv: ID3D11RenderTargetView,
}

/// Keep our own copy of a stable NV12 surface. The hardware encoder can
/// retain or modify any sample it receives, so its pool is never the cache.
#[derive(Default)]
struct StaticSurface {
    generation: Option<u64>,
    repeats: u8,
    backup: Option<(ID3D11Texture2D, DXGI_FORMAT)>,
    disabled: bool,
}

impl StaticSurface {
    fn fill(&mut self, gpu: &Gpu, dst: &ID3D11Texture2D, draw: impl FnOnce()) {
        let generation = gpu.generation.get();
        if self.disabled || self.generation != Some(generation) {
            self.generation = Some(generation);
            self.repeats = 0;
            return draw();
        }
        self.repeats = self.repeats.saturating_add(1);
        // A 30 Hz camera sent at 60 fps should never allocate a cache.
        if self.repeats < 2 {
            return draw();
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { dst.GetDesc(&mut desc) };
        if (desc.Width, desc.Height) != gpu.canvas.size
            || desc.ArraySize != 1
            || desc.MipLevels != 1
            || desc.SampleDesc.Count != 1
            || desc.SampleDesc.Quality != 0
        {
            self.disabled = true;
            return draw();
        }
        if self.backup.is_none() {
            let Ok(copy) = texture(
                &gpu.device,
                gpu.canvas.size,
                desc.Format,
                D3D11_BIND_RENDER_TARGET.0 as u32,
            ) else {
                self.disabled = true;
                return draw();
            };
            self.backup = Some((copy, desc.Format));
        }
        let (copy, format) = self.backup.as_ref().unwrap();
        if *format != desc.Format {
            self.disabled = true;
            return draw();
        }
        // All commands use the same immediate context. Copy only compatible
        // full textures and leave every destination sample independently owned.
        if self.repeats == 2 {
            draw();
            unsafe { gpu.context.CopyResource(copy, dst) };
        } else {
            unsafe { gpu.context.CopyResource(dst, copy) };
        }
    }
}

impl Video {
    pub fn new(gpu: &Gpu, software: bool) -> Result<Self> {
        let reason = if software {
            "CPU encoder explicitly requested".to_owned()
        } else if gpu.warp {
            "Software D3D11 adapter".to_owned()
        } else {
            match Self::hardware(gpu) {
                Ok(hw) => return Ok(hw),
                Err(e) => format!("{e:#}"),
            }
        };
        let (w, h) = (gpu.format.width, gpu.format.height);
        let readback = if gpu.warp {
            Readback::Warp(texture(&gpu.device, (w, h), BGRA, 0)?)
        } else {
            Readback::Shaders(
                Plane::new(&gpu.device, (w, h), DXGI_FORMAT_R8_UNORM)?,
                Plane::new(&gpu.device, (w / 2, h / 2), DXGI_FORMAT_R8G8_UNORM)?,
            )
        };
        Ok(Self {
            codec: Codec::software(gpu.format)?,
            fallback_reason: Some(reason),
            path: Input::Software(readback, None),
        })
    }
    pub fn accelerated(&self) -> bool {
        matches!(self.path, Input::Hardware(..))
    }

    fn hardware(gpu: &Gpu) -> Result<Self> {
        unsafe {
            let manager = gpu.manager()?;
            let adapter = gpu
                .device
                .cast::<IDXGIDevice>()?
                .GetAdapter()?
                .GetDesc()?
                .AdapterLuid;
            let attrs = mf::attributes()?;
            attrs.SetBlob(
                &MFT_ENUM_ADAPTER_LUID,
                &mf::pack(adapter.HighPart as u32, adapter.LowPart).to_le_bytes(),
            )?;
            let ty = |subtype| MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: subtype,
            };
            let encoders = mf::enumerate(|out, n| {
                MFTEnum2(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                    Some(&ty(MFVideoFormat_NV12)),
                    Some(&ty(MFVideoFormat_H264)),
                    &attrs,
                    out,
                    n,
                )
            })?;
            ensure!(!encoders.is_empty(), "No matching D3D11 encoder");
            let mut ptr = ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut ptr)?;
            ensure!(!ptr.is_null(), "Null video sample allocator");
            let pool = IMFVideoSampleAllocatorEx::from_raw(ptr);
            pool.SetDirectXManager(&manager)?;
            let options = mf::attributes()?;
            options.SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET.0 as u32)?;
            options.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32)?;
            pool.InitializeSampleAllocatorEx(4, 16, &options, &gpu.format.video_type(MFVideoFormat_NV12)?)?;
            let mut path = Input::Hardware(
                pool,
                manager.clone(),
                Vec::with_capacity(16),
                StaticSurface::default(),
            );
            // Fail over before publishing if either NV12 plane cannot be rendered.
            path.hardware_sample(gpu)?.context("No NV12 samples")?;
            let mut last_error = None;
            for encoder in encoders {
                match Transform::h264(gpu.format, Some((&encoder, &manager))) {
                    Ok(codec) => {
                        return Ok(Self {
                            codec: Codec::hardware(codec)?,
                            path,
                            fallback_reason: None,
                        });
                    }
                    Err(error) => {
                        last_error = Some(error);
                        let _ = encoder.ShutdownObject();
                    }
                }
            }
            Err(last_error.context("No hardware encoder")?).context("D3D11 encoder negotiation failed")
        }
    }
    /// `None` while the encoder still holds every sample of the pool.
    pub fn sample(&mut self, gpu: &Gpu) -> Result<Option<Sample>> {
        match &mut self.path {
            Input::Hardware(..) => Ok(self.path.hardware_sample(gpu)?.map(Sample::Texture)),
            Input::Software(readback, cached) => {
                let generation = gpu.generation.get();
                if *cached == Some(generation) {
                    return Ok(Some(Sample::Pixels(None)));
                }
                let buffer = readback.sample(gpu)?;
                *cached = Some(generation);
                Ok(Some(Sample::Pixels(Some(buffer))))
            }
        }
    }
}
impl Input {
    fn hardware_sample(&mut self, gpu: &Gpu) -> Result<Option<IMFSample>> {
        let Self::Hardware(pool, _manager, views, stable) = self else {
            unreachable!()
        };
        unsafe {
            // The allocator recycles only after the asynchronous MFT releases the sample.
            let sample = match pool.AllocateSample() {
                Ok(sample) => sample,
                Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            let buffer = sample.GetBufferByIndex(0)?;
            let surface: IMFDXGIBuffer = buffer.cast()?;
            let mut ptr = ptr::null_mut();
            surface.GetResource(&ID3D11Texture2D::IID, &mut ptr)?;
            ensure!(!ptr.is_null(), "Null D3D11 NV12 texture");
            let texture = ID3D11Texture2D::from_raw(ptr);
            ensure!(surface.GetSubresourceIndex()? == 0, "Unexpected NV12 subresource");
            // Same bound as the allocator. Cache descriptors, never in-flight samples.
            let view = if let Some(v) = views.iter().find(|v| v.texture == texture) {
                v
            } else {
                if views.len() == 16 {
                    views.clear();
                }
                views.push(Views {
                    y: target(&gpu.device, &texture, DXGI_FORMAT_R8_UNORM)?,
                    uv: target(&gpu.device, &texture, DXGI_FORMAT_R8G8_UNORM)?,
                    texture,
                });
                views.last().unwrap()
            };
            stable.fill(gpu, &view.texture, || gpu.convert(&view.y, &view.uv));
            buffer.SetCurrentLength(gpu.format.width * gpu.format.height * 3 / 2)?;
            Ok(Some(sample))
        }
    }
}

#[test]
fn camera_dxgi_sample_is_copied_and_cropped_on_device() -> Result<()> {
    let _com = mf::Apartment::new()?;
    let _media = mf::Media::start()?;
    let gpu = Gpu::new(
        Format {
            width: 1280,
            height: 720,
            fps: 30,
            kbps: 3000,
        },
        None,
        true,
    )?;
    let mut source = None;
    let mut layer = None;
    let pixels = (0..64).collect::<Vec<u8>>();
    gpu.upload(&mut source, (4, 4), &pixels)?;
    unsafe {
        let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &source.unwrap().texture, 0, false)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        assert!(gpu.camera_surface(&mut layer, &sample, (2, 2))?);
        assert!(!gpu.camera_surface(&mut layer, &sample, (6, 2))?);
        let stage = texture(&gpu.device, (2, 2), BGRA, 0)?;
        gpu.context.CopyResource(&stage, &layer.unwrap().texture);
        let map = ReadMap::new(&gpu.context, &stage)?;
        let bytes = map.packed(8, 2)?;
        assert_eq!(bytes.len(), 16);
        for row in 0..2 {
            assert_eq!(&bytes[row * 8..row * 8 + 8], &pixels[row * 16..row * 16 + 8]);
        }
        assert!(map.packed(8, 3).is_err());
        assert!(map.packed(9, 2).is_err());
    }
    Ok(())
}

#[test]
fn nv12_planes_match_bt709_studio_range() -> Result<()> {
    let _com = mf::Apartment::new()?;
    let _media = mf::Media::start()?;
    let gpu = Gpu::new(
        Format {
            width: 4,
            height: 4,
            fps: 30,
            kbps: 700,
        },
        None,
        true,
    )?;
    let paths = [
        Readback::Shaders(
            Plane::new(&gpu.device, (4, 4), DXGI_FORMAT_R8_UNORM)?,
            Plane::new(&gpu.device, (2, 2), DXGI_FORMAT_R8G8_UNORM)?,
        ),
        Readback::Warp(texture(&gpu.device, (4, 4), BGRA, 0)?),
    ];
    let mut layer = None;
    for (bgra, expected) in [
        ([0, 0, 0, 255], [16, 128, 128]),
        ([255, 255, 255, 255], [235, 128, 128]),
        ([0, 0, 255, 255], [63, 102, 240]),
        ([0, 255, 0, 255], [173, 42, 26]),
        ([255, 0, 0, 255], [32, 240, 118]),
    ] {
        for size in [1, 4] {
            gpu.upload(&mut layer, (size, size), &bgra.repeat((size * size) as usize))?;
            gpu.compose(layer.as_ref(), None, 0)?;
            for path in &paths {
                let data = mf::bytes(&path.sample(&gpu)?.sample()?)?;
                assert_eq!(data.len(), 24);
                for (i, value) in data.into_iter().enumerate() {
                    let channel = if i < 16 { 0 } else { 1 + i % 2 };
                    assert!(
                        value.abs_diff(expected[channel]) <= 1,
                        "{bgra:?} channel {channel} produced {value}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "Compare both paths on the same idle Windows runner"]
fn benchmark_camera_overlay() -> Result<()> {
    let _com = mf::Apartment::new()?;
    let _media = mf::Media::start()?;
    let size = (1920, 1080);
    let gpu = Gpu::new(
        Format {
            width: size.0,
            height: size.1,
            fps: 60,
            kbps: 6000,
        },
        None,
        true,
    )?;
    let path = Readback::Warp(texture(&gpu.device, size, BGRA, 0)?);
    let (mut screen, mut camera) = (None, None);
    gpu.upload(&mut screen, (1280, 720), &[48, 128, 64, 255].repeat(1280 * 720))?;
    let mut image = [0, 20, 180, 255].repeat(320 * 180);
    let mut run = |incremental: bool, frames: usize| -> Result<u64> {
        let start = std::time::Instant::now();
        let mut checksum = 0;
        for i in 0..frames {
            for px in image.as_chunks_mut::<4>().0 {
                px[1] = i as u8;
            }
            gpu.upload(&mut camera, (320, 180), &image)?;
            if incremental && i > 0 {
                gpu.refresh_overlay(camera.as_ref().unwrap(), 0)?;
            } else {
                gpu.compose(screen.as_ref(), camera.as_ref(), 0)?;
            }
            let sample = path.sample(&gpu)?.sample()?;
            checksum += mf::with_bytes(&sample, |data| Ok(u64::from(data[900 * 1920 + 1600])))?;
        }
        eprintln!(
            "PiP 1080p WARP incremental={incremental} frames={frames} elapsed_ms={}",
            start.elapsed().as_millis()
        );
        Ok(checksum)
    };
    run(false, 8)?;
    run(true, 8)?;
    for first in [false, true, false, true] {
        assert_eq!(run(first, 120)?, run(!first, 120)?);
    }
    Ok(())
}

#[test]
fn updating_only_the_camera_matches_a_full_composition() -> Result<()> {
    let _com = mf::Apartment::new()?;
    let _media = mf::Media::start()?;
    let size = (320, 180);
    let gpu = Gpu::new(
        Format {
            width: size.0,
            height: size.1,
            fps: 60,
            kbps: 700,
        },
        None,
        true,
    )?;
    let path = Readback::Warp(texture(&gpu.device, size, BGRA, 0)?);
    let read = || mf::bytes(&path.sample(&gpu)?.sample()?);
    let (mut screen, mut camera) = (None, None);
    for (w, h) in [size, (192, 144)] {
        gpu.upload(&mut screen, (w, h), &[32, 128, 64, 255].repeat((w * h) as usize))?;
        for corner in 0..4 {
            gpu.upload(&mut camera, (64, 36), &[20, 10, 220, 255].repeat(64 * 36))?;
            gpu.compose(screen.as_ref(), camera.as_ref(), corner)?;
            let previous = read()?;
            let generation = gpu.generation.get();
            gpu.upload(&mut camera, (64, 36), &[180, 220, 20, 255].repeat(64 * 36))?;
            gpu.refresh_overlay(camera.as_ref().unwrap(), corner)?;
            assert_eq!(gpu.generation.get(), generation + 1);
            let incremental = read()?;
            assert!(incremental != previous);
            gpu.compose(screen.as_ref(), camera.as_ref(), corner)?;
            assert!(
                incremental == read()?,
                "camera rectangle changed at corner {corner}"
            );
        }
    }
    Ok(())
}

#[test]
fn unchanged_gpu_frames_copy_owned_pixels_across_recycled_surfaces() -> Result<()> {
    let _com = mf::Apartment::new()?;
    let size = (64, 32);
    let gpu = Gpu::new(
        Format {
            width: size.0,
            height: size.1,
            fps: 60,
            kbps: 700,
        },
        None,
        true,
    )?;
    let bind = D3D11_BIND_RENDER_TARGET.0 as u32;
    for format in [BGRA, DXGI_FORMAT_NV12] {
        let surface = || texture(&gpu.device, size, format, bind);
        let first = match surface() {
            Ok(first) => first,
            Err(error) if format == DXGI_FORMAT_NV12 => {
                eprintln!("WARP does not provide NV12 render targets: {error}");
                continue;
            }
            Err(error) => return Err(error),
        };
        let pool = [first, surface()?, surface()?];
        let staging = texture(&gpu.device, size, format, 0)?;
        let mut stable = StaticSurface::default();
        let width = if format == BGRA { 256 } else { 64 };
        let height = if format == BGRA { 32 } else { 48 };
        let mut draws = 0;
        for i in 0..120 {
            if i == 0 || i == 60 {
                gpu.changed()?;
            }
            let value = if i < 60 { 37u8 } else { 119 };
            let dst = &pool[i % pool.len()];
            let overwrite = |byte: u8| {
                let pixels = vec![byte; width * height];
                unsafe {
                    gpu.context
                        .UpdateSubresource(dst, 0, None, pixels.as_ptr().cast(), width as u32, 0);
                }
            };
            // The allocator may have overwritten every byte since the previous use.
            overwrite(0);
            stable.fill(&gpu, dst, || {
                draws += 1;
                overwrite(value);
            });
            if i < 2 {
                assert!(stable.backup.is_none());
            }
            unsafe { gpu.context.CopyResource(&staging, dst) };
            let map = ReadMap::new(&gpu.context, &staging)?;
            assert!(
                map.blocks(width, height)?
                    .all(|row| row.iter().all(|&b| b == value))
            );
            if i == 0 {
                assert!(map.blocks(width, height + 1).is_err());
                assert!(map.blocks(width - 1, height).is_err());
            }
        }
        assert_eq!(draws, 6);
        eprintln!("Repeated GPU surface {format:?}: 120 verified frames, {draws} draws");
    }
    Ok(())
}
