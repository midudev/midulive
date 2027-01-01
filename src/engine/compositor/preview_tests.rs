use super::*;

fn nv12_pixels(frame: &PixelBuffer) -> Vec<u8> {
    let mut bytes = Vec::new();
    let lock = frame.lock_read().expect("bloqueo");
    for index in 0..2 {
        let plane = lock.plane(index).expect("plano");
        for row in 0..plane.height {
            bytes.extend_from_slice(plane.row(row, frame.width()));
        }
    }
    bytes
}

#[test]
fn gpui_displays_program_and_preview_colors_and_single_pixel_lines() {
    use gpui::{Bounds, ContentMask, DevicePixels, PaintSurface, PlatformHeadlessRenderer, Point, ScaledPixels, size};
    use gpui_apple::metal_renderer::MetalHeadlessRenderer;

    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().unwrap());
        comp.set_canvas(128, 32);
        let mut scene = Scene::new("Patrón");
        let colors = [0, 0xffffff, 0xff0000, 0x00ff00, 0x0000ff, 0x166534, 0x808080];
        for x in 0..128 {
            let rgb = colors.get(x / 16).copied().unwrap_or(if x % 2 == 0 { 0 } else { 0xffffff });
            if x < 112 && x % 16 != 0 { continue; }
            let mut src = Source::new("Banda", SourceKind::Color { rgb }, (128, 32));
            src.set_rect((x as f32, 0., if x < 112 { 16. } else { 1. }, 32.));
            scene.sources.push(src);
        }
        let layers = comp.compose(&scene, |_| None);
        let (program, preview) = comp.render_frame(&layers, Target::Program, Some((128, 32))).unwrap();
        assert_eq!(program, preview.unwrap());
        let mut renderer = MetalHeadlessRenderer::new().unwrap();
        for frame in [program, comp.render(&layers, Target::Preview(128, 32)).unwrap()] {
            let bounds = Bounds { origin: Point::default(), size: size(ScaledPixels(128.), ScaledPixels(32.)) };
            let mut scene = gpui::Scene::default();
            scene.insert_primitive(PaintSurface { order: 0, bounds, content_mask: ContentMask { bounds }, image_buffer: frame.0 });
            scene.finish();
            let image = renderer.render_scene_to_image(&scene, size(DevicePixels(128), DevicePixels(32))).unwrap();
            for x in 0..128 {
                if x < 112 && x % 16 != 8 { continue; }
                let expected = colors.get(x / 16).copied().unwrap_or(if x % 2 == 0 { 0 } else { 0xffffff });
                let pixel = image.get_pixel(x as u32, 16);
                for (i, shift) in [16, 8, 0].into_iter().enumerate() {
                    assert!(pixel[i].abs_diff((expected >> shift) as u8) <= 3, "x={x}: {pixel:?} frente a {expected:06x}");
                }
            }
        }
    });
}

#[test]
fn live_reductions_are_shared_until_the_frame_changes() {
    objc2::rc::autoreleasepool(|_| {
        let metal = MetalResources::prepare().unwrap();
        let (mut main, mut vertical) = (Compositor::new(metal.clone()), Compositor::new(metal));
        vertical.share_images(&main);
        let pool = BufferPool::new(512, 512, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709).unwrap();
        let frame = |value, stamp| {
            let mut buffer = pool.next_mut().unwrap();
            buffer.lock().unwrap().plane_mut(0).unwrap().data.fill(value);
            LayerContent::Frame(LayerFrame::Live(buffer.into_shared(), Some(stamp)))
        };
        let render = |comp: &mut Compositor, content| {
            comp.set_canvas(64, 64);
            let layer = comp.full_canvas_layer(content, 1.);
            nv12_pixels(&comp.render(&[layer], Target::Program).unwrap())
        };
        let white = frame(255, 1);
        let first = render(&mut main, white.clone());
        assert_eq!(first, render(&mut vertical, white));
        assert_eq!(main.reduced_pool.borrow().len(), 1);
        assert!(std::rc::Rc::ptr_eq(&main.reduced_pool, &vertical.reduced_pool));
        assert!(first != render(&mut main, frame(0, 2)));
    });
}

#[test]
fn static_reductions_follow_content_and_scale_and_release_on_idle() {
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().unwrap());
        comp.set_canvas(64, 64);
        let pool = BufferPool::new(512, 512, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709).unwrap();
        let raster = |value| {
            let mut buffer = pool.next_mut().unwrap();
            buffer.lock().unwrap().plane_mut(0).unwrap().data.fill(value);
            LayerContent::Frame(LayerFrame::Raster(std::rc::Rc::new(Raster {
                buffer: buffer.into_shared(), texture: Default::default(),
            })))
        };
        let mut layers = [comp.full_canvas_layer(raster(255), 1.)];
        let render = |comp: &mut Compositor, layers: &[Layer]| {
            nv12_pixels(&comp.render(layers, Target::Program).unwrap())
        };
        let first = render(&mut comp, &layers);
        assert_eq!(comp.reduced_pool.borrow().len(), 1);
        assert_eq!(comp.reduced_pool.borrow()[0].factor, 4);
        assert!(comp.reduced_pool.borrow()[0].bytes > 0);
        assert_eq!(render(&mut comp, &layers), first);
        assert_eq!(comp.reduced_pool.borrow().len(), 1);
        layers[0].w = 32.;
        render(&mut comp, &layers);
        assert!(comp.reduced_pool.borrow().iter().any(|r| r.factor == 8));
        layers[0].w = 64.;
        layers[0].content = raster(0);
        assert_ne!(render(&mut comp, &layers), first);
        comp.release_unused_pools(false, false);
        assert!(comp.reduced_pool.borrow().is_empty());
    });
}

/// Líneas de 1 px reducidas 2×, 3×, 4× y 6× (una pantalla 4K en un recuadro
/// o en el lienzo vertical): deben dar un gris uniforme, sin bandas de moiré.
#[test]
fn strong_downscales_do_not_alias_fine_lines() {
    use super::super::sys::{BufferPool, ColorMatrix};
    objc2::rc::autoreleasepool(|_| {
        let (sw, sh) = (3840usize, 64usize);
        let pool = BufferPool::new(sw as u32, sh as u32, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709).unwrap();
        let mut buffer = pool.next_mut().unwrap();
        {
            let mut lock = buffer.lock().unwrap();
            let plane = lock.plane_mut(0).unwrap();
            for y in 0..sh {
                for x in 0..sw {
                    let v = if x % 2 == 0 { 255 } else { 0 };
                    plane.data[y * plane.stride + x * 4..][..4].copy_from_slice(&[v, v, v, 255]);
                }
            }
        }
        let lines = buffer.into_shared();
        for factor in [2usize, 3, 4, 6] {
            let (w, h) = (sw / factor, 16);
            let mut comp = Compositor::new(MetalResources::prepare().expect("Metal"));
            comp.set_canvas(w as u32, h as u32);
            let mut scene = Scene::new("Líneas");
            let mut source = Source::new("Pantalla", SourceKind::Display { display_id: 1, show_cursor: false, uuid: None }, (w as u32, h as u32));
            source.set_rect((0.0, 0.0, w as f32, sh as f32 / factor as f32));
            scene.sources.push(source);
            let layers = comp.compose(&scene, |_| Some(SourceFrame { frame: lines.clone(), person: None, stamp: 1 }));
            let out = comp.render(&layers, Target::Program).unwrap();
            let luma = nv12_pixels(&out);
            let row = &luma[(sh / factor / 2) * w..][..w];
            // Lejos de los bordes (el recorte repite el texel del borde).
            let inner = &row[8..w - 8];
            let (lo, hi) = (*inner.iter().min().unwrap(), *inner.iter().max().unwrap());
            assert!(hi - lo <= 6, "{factor}×: luma entre {lo} y {hi}");
        }
    });
}

#[test]
fn opaque_clear_matches_the_drawn_background() {
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().expect("Metal"));
        comp.set_canvas(32, 32);
        let mut scene = Scene::new("Fondo");
        scene.sources.push(Source::new("Color", SourceKind::Color { rgb: 0 }, (32, 32)));
        for rgb in [0, 0xffffff, 0x808080, 0xff0000, 0x00ff00, 0x0000ff, 0x1e3a8a, 0x166534] {
            scene.sources[0].kind = SourceKind::Color { rgb };
            let mut layers = comp.compose(&scene, |_| None);
            for target in [Target::Program, Target::Preview(32, 32)] {
                layers[0].w = 32.0;
                let clear = nv12_pixels(&comp.render(&layers, target).unwrap());
                layers[0].w = 30.0;
                let draw = nv12_pixels(&comp.render(&layers, target).unwrap());
                for (a, b) in clear.chunks_exact(32).zip(draw.chunks_exact(32)) {
                    assert_eq!(&a[..28], &b[..28], "{rgb:06x} {target:?}");
                }
            }
        }
    });
}

/// Un frame NV12 con franjas de colores, como el de una cámara o un vídeo.
fn striped_frame(comp: &mut Compositor, size: (u32, u32), colors: [u32; 3]) -> PixelBuffer {
    comp.set_canvas(size.0, size.1);
    let mut scene = Scene::new("Franjas");
    for (i, rgb) in colors.into_iter().enumerate() {
        let mut source = Source::new("Franja", SourceKind::Color { rgb }, size);
        source.set_rect((i as f32 * size.0 as f32 / 3.0, 0.0, size.0 as f32 / 3.0, size.1 as f32));
        scene.sources.push(source);
    }
    let layers = comp.compose(&scene, |_| None);
    comp.render(&layers, Target::Program).unwrap()
}

#[test]
fn opaque_video_hides_the_layers_below_only_when_it_covers_them() {
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().expect("Metal"));
        let below = striped_frame(&mut comp, (384, 256), [0xffffff, 0x20ff40, 0xff2010]);
        let above = striped_frame(&mut comp, (96, 64), [0x102030, 0x3040a0, 0x000000]);
        comp.set_canvas(96, 64);
        let below = comp.full_layer(below, 1.0);
        let cover = comp.full_layer(above, 1.0);
        for target in [Target::Program, Target::Preview(64, 40)] {
            let mut render = |layers: &[Layer]| nv12_pixels(&comp.render(layers, target).unwrap());
            assert!(render(&[below.clone(), cover.clone()]) == render(std::slice::from_ref(&cover)), "{target:?}");
            let shape = Shape { w: 96.0, h: 64.0, radius: 20.0, border: 0.0, border_rgb: 0 };
            for (label, layer) in [
                ("translúcida", Layer { opacity: 0.6, ..cover.clone() }),
                ("más estrecha", Layer { w: 90.0, ..cover.clone() }),
                ("desplazada", Layer { y: 4.0, ..cover.clone() }),
                ("redondeada", Layer { fx: LayerFx { shape: Some(shape), ..LayerFx::default() }, ..cover.clone() }),
            ] {
                assert!(render(&[below.clone(), layer.clone()]) != render(&[layer]), "{label} {target:?}");
            }
        }
    });
}

#[test]
#[ignore = "medición de rendimiento"]
fn hidden_layers_gpu_cost() {
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().expect("Metal"));
        let camera = striped_frame(&mut comp, (3840, 2160), [0xffffff, 0x20ff40, 0xff2010]);
        let screen = striped_frame(&mut comp, (1920, 1080), [0x102030, 0x3040a0, 0x000000]);
        comp.set_canvas(1920, 1080);
        let (camera, screen) = (comp.full_layer(camera, 1.0), comp.full_layer(screen, 1.0));
        MEASURE_METAL.store(true, Relaxed);
        for (label, layers) in [
            ("sólo la de arriba", vec![screen.clone()]),
            ("tapada", vec![camera.clone(), screen.clone()]),
            ("casi tapada", vec![camera, Layer { w: 1919.0, ..screen }]),
        ] {
            let start = METAL_NS.load(Relaxed);
            for _ in 0..300 {
                comp.render(&layers, Target::Program).unwrap();
            }
            println!("{label}: {:.3} ms de GPU por frame", (METAL_NS.load(Relaxed) - start) as f64 / 300e6);
        }
        MEASURE_METAL.store(false, Relaxed);
    });
}

#[test]
fn batched_transitions_match_separate_submissions() {
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().expect("Metal"));
        comp.set_canvas(96, 64);
        let mut scene = Scene::new("Fundido");
        scene.sources.push(Source::new("Base", SourceKind::Color { rgb: 0x406020 }, (96, 64)));
        let first = comp.compose(&scene, |_| None);
        scene.sources[0].kind = SourceKind::Color { rgb: 0x3070ff };
        scene.sources[0].set_rect((11.0, 9.0, 51.0, 40.0));
        let second = comp.compose(&scene, |_| None);
        for target in [Target::Program, Target::Preview(64, 40)] {
            let preview = (target == Target::Program).then_some((30, 22));
            for second in [None, Some(second.as_slice())] {
                let opacity = 0.37;
                let buffer = comp.render(&first, target).unwrap();
                let mut layers = vec![comp.full_layer(buffer, if second.is_some() { 1.0 } else { opacity })];
                if let Some(second) = second {
                    let buffer = comp.render(second, target).unwrap();
                    layers.push(comp.full_layer(buffer, opacity));
                }
                let (expected, scaled) = comp.render_frame(&layers, target, preview).unwrap();
                let (actual, actual_scaled) = comp.render_transition(&first, second, opacity, target, preview).unwrap();
                assert!(nv12_pixels(&actual) == nv12_pixels(&expected), "target {target:?}, crossfade {}", second.is_some());
                assert_eq!(actual_scaled.as_ref().map(nv12_pixels), scaled.as_ref().map(nv12_pixels));
            }
        }
    });
}

#[test]
fn program_and_scaled_preview_match_separate_passes() {
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().expect("Metal"));
        let size = (192, 108);
        comp.set_canvas(size.0, size.1);
        let mut scene = Scene::new("Preview");
        for (i, rgb) in [0xff0000, 0x00ff00, 0x0000ff, 0x7f91a3, 0xffffff].into_iter().enumerate() {
            let mut source = Source::new("Banda", SourceKind::Color { rgb }, size);
            source.set_rect((i as f32 * 35.0, i as f32 * 3.0, 44.0, 89.0));
            scene.sources.push(source);
        }
        let layers = comp.compose(&scene, |_| None);
        let reference = comp.render(&layers, Target::Program).unwrap();
        for size in [(192, 108), (98, 62), (227, 151), (1, 1)] {
            let (program, preview) = comp.render_frame(&layers, Target::Program, Some(size)).unwrap();
            assert_eq!(nv12_pixels(&program), nv12_pixels(&reference));
            let preview = preview.expect("preview en el mismo envío a Metal");
            assert_eq!(preview == program, matches!(size, (192, 108) | (227, 151)));
            let expected = comp.render_preview_from_output(&reference, size.0, size.1).unwrap();
            assert_eq!((preview.width(), preview.height()), (expected.width(), expected.height()));
            assert_eq!(nv12_pixels(&preview), nv12_pixels(&expected), "preview {size:?}");
        }
    });
}
