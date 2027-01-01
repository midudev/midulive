//! Preparación de Metal, envío de comandos y reducción de texturas.

use super::*;

const SHADERS: &str = include_str!("shaders.metal");

fn build_pipeline(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    format: MTLPixelFormat,
) -> Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let shaders = (ns_string!("layer_vertex"), ns_string!("layer_fragment"));
    new_pipeline(device, library, shaders, format, "el pipeline", |attachment| {
        // Mezcla "source-over" con color premultiplicado.
        attachment.setBlendingEnabled(true);
        attachment.setRgbBlendOperation(MTLBlendOperation::Add);
        attachment.setAlphaBlendOperation(MTLBlendOperation::Add);
        attachment.setSourceRGBBlendFactor(MTLBlendFactor::One);
        attachment.setSourceAlphaBlendFactor(MTLBlendFactor::One);
        attachment.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        attachment.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    })
}

fn build_reduce_pipeline(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    format: MTLPixelFormat,
) -> Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let shaders = (ns_string!("box_vertex"), ns_string!("box_fragment"));
    new_pipeline(device, library, shaders, format, "el pipeline de reducción", |_| {})
}

/// Pipeline de un par de shaders (vértice, fragmento) con un único color de
/// salida en `format`; `configure` ajusta su mezcla. `what` lo nombra en el
/// aviso si falla.
fn new_pipeline(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    (vertex, fragment): (&NSString, &NSString),
    format: MTLPixelFormat,
    what: &str,
    configure: impl FnOnce(&MTLRenderPipelineColorAttachmentDescriptor),
) -> Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let vertex = library.newFunctionWithName(vertex)?;
    let fragment = library.newFunctionWithName(fragment)?;
    let descriptor = MTLRenderPipelineDescriptor::new();
    descriptor.setVertexFunction(Some(&vertex));
    descriptor.setFragmentFunction(Some(&fragment));
    let attachment = platform::metal::pipeline_color_attachment(&descriptor);
    attachment.setPixelFormat(format);
    configure(&attachment);
    match device.newRenderPipelineStateWithDescriptor_error(&descriptor) {
        Ok(state) => Some(state),
        Err(e) => {
            log::warn!("Metal: no se pudo crear {what}: {}", e.localizedDescription());
            None
        }
    }
}

#[derive(Clone)]
struct SharedMetal {
    device: Device,
    pipeline_y: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    pipeline_cbcr: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    reduce: [(MTLPixelFormat, Retained<ProtocolObject<dyn MTLRenderPipelineState>>); 3],
    sampler: Retained<ProtocolObject<dyn MTLSamplerState>>,
}

static SHARED_METAL: parking_lot::Mutex<Option<SharedMetal>> = parking_lot::Mutex::new(None);

impl MetalResources {
    pub fn prepare() -> Option<Self> {
        let shared = {
            let mut slot = SHARED_METAL.lock();
            if let Some(shared) = slot.as_ref() {
                shared.clone()
            } else {
                let start = std::time::Instant::now();
                let device = platform::metal::preferred_device()?;
                let library = match device
                    .newLibraryWithSource_options_error(&NSString::from_str(SHADERS), Some(&MTLCompileOptions::new()))
                {
                    Ok(library) => library,
                    Err(e) => {
                        log::warn!("Metal: error compilando shaders: {}", e.localizedDescription());
                        return None;
                    }
                };
                let pipeline_y = build_pipeline(&device, &library, MTLPixelFormat::R8Unorm)?;
                let pipeline_cbcr = build_pipeline(&device, &library, MTLPixelFormat::RG8Unorm)?;
                let reduce = [MTLPixelFormat::BGRA8Unorm, MTLPixelFormat::R8Unorm, MTLPixelFormat::RG8Unorm]
                    .map(|format| build_reduce_pipeline(&device, &library, format).map(|p| (format, p)));
                let [Some(r0), Some(r1), Some(r2)] = reduce else { return None };
                let reduce = [r0, r1, r2];
                let sampler_desc = MTLSamplerDescriptor::new();
                sampler_desc.setMinFilter(MTLSamplerMinMagFilter::Linear);
                sampler_desc.setMagFilter(MTLSamplerMinMagFilter::Linear);
                sampler_desc.setSAddressMode(MTLSamplerAddressMode::ClampToEdge);
                sampler_desc.setTAddressMode(MTLSamplerAddressMode::ClampToEdge);
                let sampler = device.newSamplerStateWithDescriptor(&sampler_desc)?;
                if crate::engine::frame_timings_enabled() {
                    log::info!("Preparación Metal: {:.2} ms", start.elapsed().as_secs_f64() * 1000.0);
                }
                let shared = SharedMetal { device, pipeline_y, pipeline_cbcr, reduce, sampler };
                *slot = Some(shared.clone());
                shared
            }
        };
        let queue = shared.device.newCommandQueue()?;
        Some(Self {
            device: shared.device,
            queue,
            pipeline_y: shared.pipeline_y,
            pipeline_cbcr: shared.pipeline_cbcr,
            reduce: shared.reduce,
            sampler: shared.sampler,
        })
    }
}

impl Compositor {

    /// Renderiza las capas en `target`: la salida de programa a resolución de
    /// lienzo (NV12 rango vídeo BT.709, para el codificador) o el preview a su
    /// tamaño en pantalla (NV12 rango completo BT.601).
    pub fn render(&mut self, layers: &[Layer], target: Target) -> Option<PixelBuffer> {
        self.render_frame(layers, target, None).map(|(frame, _)| frame)
    }

    /// La previsualización opcional lee los mismos planos que acaba de escribir
    /// Metal. Ambos trabajos se completan antes de publicar cualquiera de los dos.
    pub fn render_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        let frame = self.submit_frame(layers, target, preview_size).and_then(|p| self.complete_render(p));
        // Un fallo en la conversión opcional no debe estropear el fotograma de emisión.
        frame.or_else(|| preview_size.and_then(|_| self.render(layers, target).map(|frame| (frame, None))))
    }

    /// Encola la composición de un fotograma en la GPU (`commit`) sin esperar aún:
    /// permite encadenar ambos lienzos en la misma cola Metal antes de esperar.
    pub fn submit_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        let command = self.metal.queue.commandBuffer()?;
        self.commit_frame(layers, target, preview_size, command)
    }

    /// Las escenas intermedias, el fundido y su preview comparten un envío. Las
    /// capas mantienen vivos los buffers del pool hasta que termina la GPU.
    #[cfg(test)]
    pub fn render_transition(
        &mut self,
        first: &[Layer],
        second: Option<&[Layer]>,
        opacity: f32,
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        let pending = self.submit_transition(first, second, opacity, target, preview_size)?;
        self.complete_render(pending)
    }

    pub fn submit_transition(
        &mut self,
        first: &[Layer],
        second: Option<&[Layer]>,
        opacity: f32,
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        let command = self.metal.queue.commandBuffer()?;
        // Conserva las superficies durante todo el comando. El pase final lee
        // las mismas texturas Metal para que el driver vea la dependencia.
        let Some((_first_frame, first_planes)) = self.encode_layers(first, target, &command) else {
            return self.abort_submit();
        };
        let second_frame = match second {
            Some(layers) => match self.encode_layers(layers, target, &command) {
                Some(v) => Some(v),
                None => return self.abort_submit(),
            },
            None => None,
        };
        let mut layers = arrayvec::ArrayVec::<Layer, 2>::new();
        let format = target.format();
        let first_opacity = if second_frame.is_some() { 1.0 } else { opacity };
        layers.push(self.full_canvas_layer(LayerContent::Rendered(first_planes, format), first_opacity));
        if let Some((_, planes)) = &second_frame {
            layers.push(self.full_canvas_layer(LayerContent::Rendered(planes.clone(), format), opacity));
        }
        self.commit_frame(&layers, target, preview_size, command)
    }

    /// Si un envío falla a medias, su comando no llega a la GPU: suelta las
    /// texturas que retenía y las copias reducidas, que quizá nunca se pintaron.
    fn abort_submit<T>(&mut self) -> Option<T> {
        self.reduced_pool.borrow_mut().clear();
        self.in_flight_textures.clear();
        None
    }

    fn encode_layers(&mut self, layers: &[Layer], target: Target, command: &CommandBuffer) -> Option<(PixelBuffer, [Texture; 2])> {
        let buffer = match target {
            Target::Program => {
                let (w, h) = self.canvas;
                if self.out_pool.as_ref().is_none_or(|p| (p.width, p.height) != (w, h)) {
                    self.out_pool =
                        BufferPool::new(w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, ColorMatrix::Bt709);
                }
                self.out_pool.as_ref()?.next()?
            }
            Target::Preview(pw, ph) => self.preview_buffer(pw, ph)?,
        };
        let targets = self.nv12_textures(&buffer, MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead)?;
        self.draw(layers, &targets, command, target.format())?;
        Some((buffer, targets))
    }

    fn commit_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
        command: Retained<CommandBuffer>,
    ) -> Option<PendingRender> {
        debug_assert!(preview_size.is_none() || target == Target::Program);
        let Some((buffer, targets)) = self.encode_layers(layers, target, &command) else {
            return self.abort_submit();
        };
        let preview = preview_size.and_then(|(w, h)| {
            if direct_preview(&buffer, w, h) {
                self.preview_pool = None;
                return Some(buffer.clone());
            }
            let buffer = self.preview_buffer(w, h)?;
            let dest = self.nv12_textures(&buffer, MTLTextureUsage::RenderTarget)?;
            let layer = self.full_canvas_layer(LayerContent::Rendered(targets, target.format()), 1.0);
            self.draw(&[layer], &dest, &command, Target::Preview(w, h).format())?;
            Some(buffer)
        });
        command.commit();
        Some(PendingRender { command, buffer, preview })
    }

    pub fn complete_render(&mut self, pending: PendingRender) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        pending.command.waitUntilCompleted();
        if MEASURE_METAL.load(Relaxed) {
            let time = pending.command.GPUEndTime() - pending.command.GPUStartTime();
            METAL_NS.fetch_add((time * 1e9) as u64, Relaxed);
            if pending.preview.as_ref().is_some_and(|p| p != &pending.buffer) {
                SCALED_PREVIEWS.fetch_add(1, Relaxed);
            }
        }
        self.in_flight_textures.clear();
        self.frames_since_flush = self.frames_since_flush.wrapping_add(1);
        if self.frames_since_flush.is_multiple_of(60)
            && let Some(cache) = &self.tex_cache
        {
            cache.flush();
        }
        if pending.command.status() != MTLCommandBufferStatus::Completed {
            self.reduced_pool.borrow_mut().clear();
            return None;
        }
        Some((pending.buffer, pending.preview))
    }

    fn preview_buffer(&mut self, pw: u32, ph: u32) -> Option<PixelBuffer> {
        let (pw, ph) = (pw.max(16) & !1, ph.max(16) & !1);
        if self.preview_pool.as_ref().is_none_or(|p| (p.width, p.height) != (pw, ph)) {
            self.preview_pool = BufferPool::new(pw, ph, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, ColorMatrix::Bt601);
        }
        self.preview_pool.as_ref()?.next()
    }

    /// Capa que cubre todo el lienzo con `frame` (un render anterior).
    pub fn full_layer(&self, frame: PixelBuffer, opacity: f32) -> Layer {
        self.full_canvas_layer(LayerContent::Frame(LayerFrame::Live(frame, None)), opacity)
    }

    pub(super) fn full_canvas_layer(&self, content: LayerContent, opacity: f32) -> Layer {
        Layer::at(content, 0.0, 0.0, self.canvas.0 as f32, self.canvas.1 as f32, opacity)
    }

    /// Preview a partir de la salida de programa ya renderizada (una sola capa).
    pub fn render_preview_from_output(&mut self, output: &PixelBuffer, pw: u32, ph: u32) -> Option<PixelBuffer> {
        if direct_preview(output, pw, ph) {
            self.preview_pool = None;
            return Some(output.clone());
        }
        let layer = self.full_layer(output.clone(), 1.0);
        self.render(&[layer], Target::Preview(pw, ph))
    }

    fn nv12_textures(&mut self, buffer: &PixelBuffer, usage: MTLTextureUsage) -> Option<[Texture; 2]> {
        Some([
            self.plane_texture(buffer, 0, MTLPixelFormat::R8Unorm, usage)?,
            self.plane_texture(buffer, 1, MTLPixelFormat::RG8Unorm, usage)?,
        ])
    }

    fn plane_texture(&mut self, buffer: &PixelBuffer, plane: usize, format: MTLPixelFormat, usage: MTLTextureUsage) -> Option<Texture> {
        let width = CVPixelBufferGetWidthOfPlane(&buffer.0, plane);
        let height = CVPixelBufferGetHeightOfPlane(&buffer.0, plane);
        // Los buffers no planares (BGRA) devuelven 0 en las consultas por plano.
        let (width, height) = if width == 0 { (buffer.width(), buffer.height()) } else { (width, height) };
        if let Some(cache) = &self.tex_cache
            && let Some(cached) = cache.texture(buffer, plane, format, width, height, usage)
        {
            let texture = cached.texture.clone();
            self.in_flight_textures.push(cached);
            return Some(texture);
        }
        self.uncached_plane_texture(buffer, plane, format, width, height, usage)
    }

    fn uncached_plane_texture(
        &mut self,
        buffer: &PixelBuffer,
        plane: usize,
        format: MTLPixelFormat,
        width: usize,
        height: usize,
        usage: MTLTextureUsage,
    ) -> Option<Texture> {
        let surface = CVPixelBufferGetIOSurface(Some(&buffer.0))?;
        let layout = (format, width, height, usage);
        let descriptor = if let Some((_, hit)) = self.descriptors.iter().find(|(key, _)| *key == layout) {
            hit
        } else {
            let descriptor = platform::metal::texture_2d_descriptor(format, width, height)?;
            descriptor.setUsage(usage);
            if self.descriptors.len() == MAX_TEXTURE_LAYOUTS {
                self.descriptors.pop_front();
            }
            self.descriptors.push_back((layout, descriptor));
            &self.descriptors.back()?.1
        };
        self.metal.device.newTextureWithDescriptor_iosurface_plane(descriptor, &surface, plane)
    }

    fn draw(&mut self, layers: &[Layer], planes: &[Texture; 2], command: &CommandBuffer, target: Format) -> Option<()> {
        let (cw, ch) = (self.canvas.0 as f32, self.canvas.1 as f32);
        // Píxeles de destino por píxel de lienzo (para el antialias de las formas).
        let k = planes[0].width() as f32 / cw.max(1.0);
        // Una capa de color opaco que cubre todo el destino tapa por completo las
        // anteriores. Sus tamaños nativos ya se han resuelto para el editor.
        let background = layers.iter().enumerate().rev().find_map(|(i, layer)| {
            let LayerContent::Color(rgb) = layer.content else { return None };
            (layer.opacity >= 1.0 && layer.fx.shadow.is_none() && layer.fx.shape.is_none() && layer.fx.person.is_none()
                && layer.x <= 0.0 && layer.y <= 0.0 && layer.x + layer.w >= cw && layer.y + layer.h >= ch)
                .then_some((i + 1, rgb))
        });
        let (first, rgb) = background.unwrap_or((0, 0));
        let layers = &layers[first..];
        // Texturas de origen (una vez por capa, compartidas por ambos pases).
        let mut prepared = std::mem::take(&mut self.prepared);
        prepared.reserve(layers.len());
        for layer in layers {
            if layer.x >= cw || layer.y >= ch || layer.x + layer.w <= 0.0 || layer.y + layer.h <= 0.0 {
                continue;
            }
            let mut uniforms = Uniforms {
                rect: [
                    layer.x / cw * 2.0 - 1.0,
                    1.0 - layer.y / ch * 2.0,
                    (layer.x + layer.w) / cw * 2.0 - 1.0,
                    1.0 - (layer.y + layer.h) / ch * 2.0,
                ],
                color: [0.0; 4],
                decode: [0.0, 1.0, 1.0, layer.opacity.clamp(0.0, 1.0)],
                region: layer.region,
                modes: [0, 1, 0, 0],
                shape: [0.0; 4],
                quad: [layer.w * k, layer.h * k, 0.0, 0.0],
                border: [0.0; 4],
                fx: [0, 0, 0, i32::from(layer.region != FULL_REGION)],
            };
            if let Some(shape) = layer.fx.shape {
                uniforms.fx[0] = layer.fx.shadow.is_none() as i32;
                uniforms.shape = [shape.w * k, shape.h * k, shape.radius * k, shape.border * k];
                let [r, g, b] = platform::cg::rgb_components(shape.border_rgb).map(|c| c as f32);
                uniforms.border = [r, g, b, 1.0];
            }
            if let Some((clear, opaque)) = layer.fx.fade && (opaque - clear).abs() > 0.0001 {
                uniforms.fx[0] = 2;
                uniforms.shape[0] = clear;
                uniforms.shape[1] = (opaque - clear).recip();
            }
            if let Some((blur, alpha)) = layer.fx.shadow {
                uniforms.fx[2] = 1;
                uniforms.quad[2] = blur * k;
                uniforms.quad[3] = alpha;
            }
            let person = match &layer.fx.person {
                Some(mask) => match self.plane_texture(mask, 0, MTLPixelFormat::R8Unorm, MTLTextureUsage::ShaderRead) {
                    Some(texture) => {
                        uniforms.fx[1] = 1;
                        Some(texture)
                    }
                    None => None,
                },
                None => None,
            };
            match &layer.content {
                LayerContent::Color(rgb) => {
                    let [r, g, b] = platform::cg::rgb_components(*rgb).map(|c| c as f32);
                    uniforms.color = [r, g, b, 1.0];
                    prepared.push((uniforms, None, None, person, None));
                }
                LayerContent::Rendered([y, cbcr], format) => {
                    uniforms.set_nv12(format.matrix == ColorMatrix::Bt601, format.video_range, false);
                    prepared.push((uniforms, Some(y.clone()), Some(cbcr.clone()), None, None));
                }
                LayerContent::Frame(LayerFrame::Raster(image)) => {
                    let texture = match image.texture.get() {
                        Some(texture) => texture.clone(),
                        None => {
                            let (w, h) = (image.buffer.width(), image.buffer.height());
                            let Some(texture) = self.uncached_plane_texture(
                                &image.buffer,
                                0,
                                MTLPixelFormat::BGRA8Unorm,
                                w,
                                h,
                                MTLTextureUsage::ShaderRead,
                            ) else {
                                continue;
                            };
                            let _ = image.texture.set(texture.clone());
                            texture
                        }
                    };
                    uniforms.modes[0] = 1;
                    prepared.push((uniforms, Some(texture), None, person, Some(ReductionKey::Raster(std::rc::Rc::downgrade(image)))));
                }
                LayerContent::Frame(LayerFrame::Live(frame, stamp)) => {
                    let format = CVPixelBufferGetPixelFormatType(&frame.0);
                    let p3 = frame.is_p3();
                    if format == kCVPixelFormatType_32BGRA {
                        let Some(tex) = self.plane_texture(frame, 0, MTLPixelFormat::BGRA8Unorm, MTLTextureUsage::ShaderRead) else {
                            continue;
                        };
                        uniforms.modes[0] = 1;
                        uniforms.modes[1] = 1 | (i32::from(p3) << 1);
                        prepared.push((uniforms, Some(tex), None, person, stamp.map(ReductionKey::Frame)));
                    } else if format == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
                        || format == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
                    {
                        let Some([y, c]) = self.nv12_textures(frame, MTLTextureUsage::ShaderRead) else { continue };
                        uniforms.set_nv12(is_bt601(frame), format == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, p3);
                        prepared.push((uniforms, Some(y), Some(c), person, stamp.map(ReductionKey::Frame)));
                    } else if !self.warned_format {
                        self.warned_format = true;
                        log::warn!("Formato de píxel no soportado en una fuente: {format:#x}");
                    }
                }
            }
        }

        // Con las texturas ya listas: si a la capa que tapa le fallara la suya, se
        // seguiría viendo lo que hay debajo.
        if let Some(cover) = prepared.iter().rposition(|(uniforms, ..)| uniforms.hides_what_is_below()) {
            prepared.drain(..cover);
        }
        self.reduce_strong_downscales(&mut prepared, command)?;

        let flags = (target.matrix == ColorMatrix::Bt709) as i32 | ((target.video_range as i32) << 1);
        let [y, cb, cr] = target.background(rgb);
        let passes = [
            (&planes[0], &self.metal.pipeline_y, 1i32, [y, 0.0]),
            (&planes[1], &self.metal.pipeline_cbcr, 2i32, [cb, cr]),
        ];
        for (texture, pipeline, plane_mode, clear) in passes {
            let descriptor = MTLRenderPassDescriptor::new();
            let attachment = platform::metal::pass_color_attachment(&descriptor);
            attachment.setTexture(Some(texture));
            attachment.setLoadAction(MTLLoadAction::Clear);
            attachment.setStoreAction(MTLStoreAction::Store);
            attachment.setClearColor(MTLClearColor { red: clear[0], green: clear[1], blue: 0.0, alpha: 1.0 });
            let encoder = command.renderCommandEncoderWithDescriptor(&descriptor)?;
            encoder.setViewport(MTLViewport {
                originX: 0.0,
                originY: 0.0,
                width: texture.width() as f64,
                height: texture.height() as f64,
                znear: 0.0,
                zfar: 1.0,
            });
            encoder.setRenderPipelineState(pipeline);
            encoder.set_fragment_sampler(&self.metal.sampler, 0);
            for (uniforms, tex0, tex1, person, _) in &prepared {
                let mut uniforms = *uniforms;
                uniforms.modes[2] = plane_mode;
                uniforms.modes[3] = flags;
                encoder.set_vertex_value(&uniforms, 0);
                encoder.set_fragment_value(&uniforms, 0);
                encoder.set_fragment_texture(tex0.as_deref(), 0);
                encoder.set_fragment_texture(tex1.as_deref().or(tex0.as_deref()), 1);
                encoder.set_fragment_texture(person.as_deref(), 2);
                encoder.draw_triangles(0, 6);
            }
            encoder.endEncoding();
        }
        prepared.clear();
        self.prepared = prepared;
        Some(())
    }
}

/// GPUI puede leer directamente el programa BT.709. Por encima del
/// umbral lineal se mantiene el filtrado Lanczos del compositor.
pub(in crate::engine) fn direct_preview(frame: &PixelBuffer, w: u32, h: u32) -> bool {
    frame.width() * 4 <= w as usize * 5 && frame.height() * 4 <= h as usize * 5
}

/// Una capa lista para dibujar: sus uniformes y sus texturas (plano principal,
/// croma y máscara de la persona).
pub(super) type PreparedLayer = (Uniforms, Option<Texture>, Option<Texture>, Option<Texture>, Option<ReductionKey>);

#[derive(Clone)]
pub(super) enum ReductionKey {
    Raster(std::rc::Weak<Raster>),
    Frame(u64),
}

impl ReductionKey {
    fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Frame(a), Self::Frame(b)) => a == b,
            (Self::Raster(a), Self::Raster(b)) => a.ptr_eq(b),
            _ => false,
        }
    }

    fn reusable(&self) -> bool {
        matches!(self, Self::Frame(_)) || matches!(self, Self::Raster(r) if r.strong_count() == 0)
    }
}

/// Las dos escenas envían sus comandos en orden a la misma cola de Metal.
/// El formato distingue la luma del croma del mismo sello de publicación.
pub(super) struct Reduction {
    texture: Texture,
    pub(super) bytes: usize,
    used: bool,
    source: Option<ReductionKey>,
    pub(super) factor: usize,
}

const REDUCED_POOL_BYTES: usize = 24 * 1024 * 1024;
const REDUCED_POOL_MAX: usize = 6;

/// Reducción (texels de origen por píxel de destino, en el eje mayor) con la
/// que se dibujará `texture` en la capa.
fn downscale(uniforms: &Uniforms, texture: &Texture) -> f32 {
    let [u0, v0, u1, v1] = uniforms.region;
    let sx = (u1 - u0).abs() * texture.width() as f32 / uniforms.quad[0].max(1.0);
    let sy = (v1 - v0).abs() * texture.height() as f32 / uniforms.quad[1].max(1.0);
    sx.max(sy)
}

/// Factor de reducción previa (potencia de 2) que deja `scale` en 2× o menos.
fn reduction_factor(scale: f32) -> usize {
    if scale <= 2.5 {
        return 1;
    }
    let levels = (scale / 2.0).log2().ceil().clamp(1.0, 6.0) as u32;
    1 << levels
}

impl Compositor {
    /// Las texturas que se reducen más de 2,5× (una pantalla 4K en un recuadro
    /// o en el lienzo vertical) se sustituyen por una copia reducida por bloques
    /// hasta que quede 2× o menos: el Lanczos de 4 taps sólo filtra bien hasta
    /// ahí y, sin ella, las líneas finas y el texto salen con moiré y parpadean
    /// al moverse. Sale en la GPU, en el mismo comando, antes de dibujar.
    fn reduce_strong_downscales(
        &mut self,
        prepared: &mut [PreparedLayer],
        command: &CommandBuffer,
    ) -> Option<()> {
        let mut pool = self.reduced_pool.borrow_mut();
        for entry in pool.iter_mut() {
            entry.used = false;
        }
        for (uniforms, tex0, tex1, _, key) in prepared.iter_mut() {
            for slot in [tex0, tex1] {
                let Some(texture) = slot.as_ref() else { continue };
                let n = reduction_factor(downscale(uniforms, texture));
                if n == 1 {
                    continue;
                }
                if let Some(source) = key.as_ref()
                    && let Some(hit) = pool.iter_mut().find(|r| {
                        r.factor == n && r.texture.pixelFormat() == texture.pixelFormat()
                            && r.source.as_ref().is_some_and(|s| s.matches(source))
                    })
                {
                    hit.used = true;
                    *slot = Some(hit.texture.clone());
                    continue;
                }
                let format = texture.pixelFormat();
                let Some((_, pipeline)) = self.metal.reduce.iter().find(|(f, _)| *f == format) else { continue };
                let (w, h) = (texture.width().div_ceil(n), texture.height().div_ceil(n));
                let free = pool.iter().position(|r| {
                    !r.used && r.source.as_ref().is_none_or(ReductionKey::reusable)
                        && r.texture.pixelFormat() == format && (r.texture.width(), r.texture.height()) == (w, h)
                });
                let ix = match free {
                    Some(ix) => ix,
                    None => {
                        let Some(created) = platform::metal::private_texture(&self.metal.device, format, w, h) else {
                            continue;
                        };
                        pool.push(Reduction {
                            bytes: created.allocatedSize(), texture: created, used: false, source: None, factor: n,
                        });
                        pool.len() - 1
                    }
                };
                let entry = &mut pool[ix];
                entry.used = true;
                let reduced = entry.texture.clone();
                let descriptor = MTLRenderPassDescriptor::new();
                let attachment = platform::metal::pass_color_attachment(&descriptor);
                attachment.setTexture(Some(&reduced));
                attachment.setLoadAction(MTLLoadAction::DontCare);
                attachment.setStoreAction(MTLStoreAction::Store);
                let encoder = command.renderCommandEncoderWithDescriptor(&descriptor)?;
                encoder.setRenderPipelineState(pipeline);
                encoder.set_fragment_sampler(&self.metal.sampler, 0);
                encoder.set_fragment_value(&[n as f32, w as f32, h as f32, 0.0], 0);
                encoder.set_fragment_texture(Some(texture), 0);
                encoder.draw_triangles(0, 3);
                encoder.endEncoding();
                entry.source = key.clone();
                entry.factor = n;
                *slot = Some(reduced);
            }
        }
        // Las capas aún conservan las texturas que necesita este comando.
        let mut bytes: usize = pool.iter().map(|r| r.bytes).sum();
        while pool.len() > REDUCED_POOL_MAX || bytes > REDUCED_POOL_BYTES {
            let ix = pool.iter().position(|r| !r.used).unwrap_or(0);
            bytes -= pool.remove(ix).bytes;
        }
        Some(())
    }
}

/// ¿El frame declara matriz BT.601? (Por defecto se asume BT.709.)
fn is_bt601(frame: &PixelBuffer) -> bool {
    frame.is_bt601()
}
