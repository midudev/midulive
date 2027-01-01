//! WebKit: página web en una ventana fuera de pantalla. Su imagen se toma con
//! instantáneas o tal y como ya la tiene compuesta macOS (`LiveView`).
//! Todo en el hilo principal (los tipos de AppKit/WebKit no son `Send`).

use crate::cv::PixelBufferMut;
use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSColorSpace, NSImage, NSWindow, NSWindowCollectionBehavior, NSWindowSharingType,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CFGetTypeID, CFRetained, CFType, CFTypeID, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGColor, CGImage};
use objc2_core_video::CVPixelBufferGetIOSurface;
use objc2_foundation::{NSError, NSNumber, NSObjectNSKeyValueCoding, NSString, NSURL, NSURLRequest, ns_string};
use objc2_io_surface::IOSurfaceRef;
use objc2_quartz_core::{CALayer, CATransform3D};
use objc2_web_kit::{
    WKAudiovisualMediaTypes, WKInactiveSchedulingPolicy, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKSnapshotConfiguration, WKUserScript, WKUserScriptInjectionTime, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore,
};
use std::ffi::c_void;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

pub struct NavIvars {
    terminated: Arc<AtomicBool>,
    allowed_file_root: Arc<Mutex<Option<PathBuf>>>,
}

fn is_allowed_web_scheme(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "about" | "data" | "blob")
}

fn is_file_url_prefix(url: &str) -> bool {
    url.as_bytes().get(..7).is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"))
}

fn is_local_file_url(url: &NSURL) -> bool {
    if !url.isFileURL() {
        return false;
    }
    match url.host().map(|h| h.to_string()) {
        None => true,
        Some(host) if host.is_empty() || host.eq_ignore_ascii_case("localhost") => true,
        Some(_) => false,
    }
}

/// `file` con la consulta y el fragmento de `original` (`?canal=x#y`).
fn with_query(file: &NSURL, original: &NSURL) -> Retained<NSURL> {
    let mut url = match file.absoluteString() {
        Some(url) => url.to_string(),
        None => return objc2::Message::retain(file),
    };
    for (mark, part) in [('?', original.query()), ('#', original.fragment())] {
        if let Some(part) = part {
            url.push(mark);
            url.push_str(&part.to_string());
        }
    }
    NSURL::URLWithString(&NSString::from_str(&url)).unwrap_or_else(|| objc2::Message::retain(file))
}

fn canonical_or_clean(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_sensitive_or_broad_dir(dir: &Path) -> bool {
    let dir = canonical_or_clean(dir);
    if matches!(
        dir.to_str(),
        Some("/" | "/Users" | "/tmp" | "/private/tmp" | "/var" | "/private/var")
    ) {
        return true;
    }
    for prefix in ["/etc", "/private/etc", "/System", "/Library"] {
        if dir.starts_with(canonical_or_clean(Path::new(prefix))) {
            return true;
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let home = canonical_or_clean(&home);
        for broad in [
            home.clone(),
            home.join("Downloads"),
            home.join("Desktop"),
            home.join("Documents"),
        ] {
            if dir == canonical_or_clean(&broad) {
                return true;
            }
        }
        if dir.starts_with(canonical_or_clean(&home.join("Library"))) {
            return true;
        }
        if let Ok(rel) = dir.strip_prefix(&home)
            && let Some(std::path::Component::Normal(first)) = rel.components().next()
            && first.to_string_lossy().starts_with('.')
        {
            return true;
        }
    }
    false
}

fn file_path_allowed(allowed_root: Option<&Path>, target: &Path) -> bool {
    let Some(root) = allowed_root else { return false };
    if target.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return false;
    }
    let root = canonical_or_clean(root);
    let target = canonical_or_clean(target);
    target.starts_with(&root)
}

define_class!(
    // SAFETY: NSObject no tiene requisitos de subclase; sólo se usa en el hilo principal.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MiduliveWebNavDelegate"]
    #[ivars = NavIvars]
    struct NavDelegate;

    // SAFETY: NSObjectProtocol no tiene requisitos adicionales.
    unsafe impl NSObjectProtocol for NavDelegate {}

    // SAFETY: firma idéntica a la de WKNavigationDelegate.
    unsafe impl WKNavigationDelegate for NavDelegate {
        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn web_content_terminated(&self, _view: &WKWebView) {
            self.ivars().terminated.store(true, Ordering::Release);
        }

        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_policy(
            &self,
            _view: &WKWebView,
            navigation_action: &WKNavigationAction,
            decision_handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            // SAFETY: `navigation_action` es válido durante el callback de WebKit en el hilo principal.
            let (request, target_frame) = unsafe { (navigation_action.request(), navigation_action.targetFrame()) };
            let is_main_frame = target_frame.as_ref().is_none_or(|frame| unsafe { frame.isMainFrame() });
            let allow = request
                .URL()
                .and_then(|url| {
                    let scheme = url.scheme()?.to_string().to_ascii_lowercase();
                    if is_allowed_web_scheme(&scheme) {
                        if is_main_frame
                            && let Ok(mut guard) = self.ivars().allowed_file_root.lock()
                        {
                            *guard = None;
                        }
                        return Some(true);
                    }
                    if scheme == "file" {
                        if !is_local_file_url(&url) {
                            return Some(false);
                        }
                        let path = url.path()?.to_string();
                        let guard = self.ivars().allowed_file_root.lock().ok()?;
                        return Some(file_path_allowed(guard.as_deref(), Path::new(&path)));
                    }
                    Some(false)
                })
                .unwrap_or(false);
            let policy = if allow { WKNavigationActionPolicy::Allow } else { WKNavigationActionPolicy::Cancel };
            decision_handler.call((policy,));
        }
    }
);

impl NavDelegate {
    fn new(mtm: MainThreadMarker, terminated: Arc<AtomicBool>, allowed_file_root: Arc<Mutex<Option<PathBuf>>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(NavIvars { terminated, allowed_file_root });
        // SAFETY: `init` de NSObject sobre instancia recién reservada.
        unsafe { msg_send![super(this), init] }
    }
}

/// Página cargada en una ventana sin bordes fuera de pantalla.
pub struct WebPage {
    window: Retained<NSWindow>,
    view: Retained<WKWebView>,
    _delegate: Retained<NavDelegate>,
    terminated: Arc<AtomicBool>,
    allowed_file_root: Arc<Mutex<Option<PathBuf>>>,
    /// La página está a 1× (un píxel por punto) en cualquier pantalla.
    one_x: bool,
    snapshot: Retained<WKSnapshotConfiguration>,
    /// Un solo píxel (ver `ping`).
    dot: Retained<WKSnapshotConfiguration>,
    completion: RcBlock<dyn Fn(*mut NSImage, *mut NSError)>,
}

/// Activa o desactiva la detección de oclusión (método privado, si existe).
/// Fuera de pantalla la ventana cuenta como tapada y WebKit pausa animaciones,
/// vídeos y requestAnimationFrame.
fn set_awake(view: &WKWebView, awake: bool) {
    let selector = objc2::sel!(_setWindowOcclusionDetectionEnabled:);
    // SAFETY: respondsToSelector: es de NSObject; el método privado sólo se
    // llama si existe, con su firma (BOOL) → void.
    unsafe {
        let responds: bool = objc2::msg_send![view, respondsToSelector: selector];
        if responds {
            let _: () = objc2::msg_send![view, _setWindowOcclusionDetectionEnabled: !awake];
        }
    }
}

/// Capas que se miran como mucho para saber si la página ha cambiado.
const MAX_LAYERS: usize = 512;

/// Lo que WebKit deja en `contents` de sus capas es un tipo privado de
/// QuartzCore que envuelve la superficie donde ha pintado.
struct LayerImages {
    type_id: CFTypeID,
    surface: unsafe extern "C-unwind" fn(&CFType) -> Option<NonNull<IOSurfaceRef>>,
}

/// `None` si este macOS no tiene las funciones.
fn layer_images() -> Option<&'static LayerImages> {
    static IMAGES: LazyLock<Option<LayerImages>> = LazyLock::new(|| {
        // SAFETY: nombres terminados en nulo; las funciones sólo se usan si
        // existen y con su firma: `CFTypeID CAIOSurfaceGetTypeID(void)` e
        // `IOSurfaceRef CAIOSurfaceGetIOSurface(CAIOSurfaceRef)`.
        unsafe {
            let find = |name: &std::ffi::CStr| NonNull::new(libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()));
            let type_id = std::mem::transmute::<NonNull<c_void>, unsafe extern "C-unwind" fn() -> CFTypeID>(
                find(c"CAIOSurfaceGetTypeID")?,
            );
            let surface = std::mem::transmute::<
                NonNull<c_void>,
                unsafe extern "C-unwind" fn(&CFType) -> Option<NonNull<IOSurfaceRef>>,
            >(find(c"CAIOSurfaceGetIOSurface")?);
            Some(LayerImages { type_id: type_id(), surface })
        }
    });
    IMAGES.as_ref()
}

fn hash_numbers(hash: &mut DefaultHasher, numbers: &[f64]) {
    for number in numbers {
        number.to_bits().hash(hash);
    }
}

fn hash_transform(hash: &mut DefaultHasher, t: &CATransform3D) {
    hash_numbers(hash, &[
        t.m11, t.m12, t.m13, t.m14, t.m21, t.m22, t.m23, t.m24, t.m31, t.m32, t.m33, t.m34, t.m41, t.m42, t.m43, t.m44,
    ]);
}

fn hash_color(hash: &mut DefaultHasher, color: Option<&CGColor>) {
    let count = CGColor::number_of_components(color);
    let components = CGColor::components(color);
    count.hash(hash);
    if !components.is_null() {
        // SAFETY: `components` apunta a `count` valores que viven lo que el color.
        hash_numbers(hash, unsafe { std::slice::from_raw_parts(components, count) });
    }
    CGColor::color_space(color).map(|space| CFRetained::as_ptr(&space)).hash(hash);
}

/// Lo que se va viendo al recorrer las capas de una página.
struct Walk {
    hash: DefaultHasher,
    /// Capas que quedan por mirar como mucho.
    left: usize,
    /// Alguna puede cambiar sin que se note en `hash` (animaciones, filtros).
    moving: bool,
    /// Hay algo en 3D.
    deep: bool,
    /// La primera capa de WebKit: contiene toda la página.
    page: Option<u64>,
}

impl Walk {
    fn new() -> Self {
        Self { hash: DefaultHasher::new(), left: MAX_LAYERS, moving: false, deep: false, page: None }
    }

    fn print(&self) -> Option<u64> {
        (!self.moving).then(|| self.hash.finish())
    }
}

/// Añade a `walk` todo lo que decide el aspecto de `layer` y de las que
/// contiene. `None` si hay alguna que no se conoce.
fn walk_layer(layer: &CALayer, walk: &mut Walk) -> Option<()> {
    walk.left = walk.left.checked_sub(1)?;
    let class = AnyObject::class(layer).name().to_bytes();
    // AppKit observa las capas de las barras de desplazamiento, y eso les cambia el nombre.
    match class.strip_prefix(b"NSKVONotifying_").unwrap_or(class) {
        b"WKCompositingLayer" => {
            walk.page.get_or_insert(std::ptr::from_ref(layer) as u64);
        }
        b"CALayer" | b"NSViewBackingLayer" | b"_NSViewBackingLayer" | b"CATransformLayer" => {}
        // Se dibujan como las demás, pero lo suyo (la forma, el cristal) no está en `hash`.
        b"CAShapeLayer" | b"CABackdropLayer" => walk.moving = true,
        // Vídeos, contenido de otros procesos…
        _ => return None,
    }
    walk.moving |= layer.animationKeys().is_some_and(|keys| keys.count() > 0)
        || layer.filters().is_some_and(|filters| filters.count() > 0)
        || layer.backgroundFilters().is_some_and(|filters| filters.count() > 0)
        || layer.compositingFilter().is_some();
    let hash = &mut walk.hash;
    let (position, anchor, bounds, crop) = (layer.position(), layer.anchorPoint(), layer.bounds(), layer.contentsRect());
    hash_numbers(hash, &[
        position.x, position.y, layer.zPosition(), anchor.x, anchor.y, layer.anchorPointZ(),
        bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height,
        crop.origin.x, crop.origin.y, crop.size.width, crop.size.height, layer.contentsScale(),
        layer.opacity().into(), layer.cornerRadius(), layer.borderWidth(),
    ]);
    for transform in [layer.transform(), layer.sublayerTransform()] {
        hash_transform(hash, &transform);
        walk.deep |= !transform.is_affine();
    }
    hash_color(hash, layer.backgroundColor().as_deref());
    hash_color(hash, layer.borderColor().as_deref());
    (layer.isHidden(), layer.isDoubleSided(), layer.isGeometryFlipped(), layer.masksToBounds(), layer.maskedCorners().0)
        .hash(hash);
    // SAFETY: `contents` puede ser cualquier objeto; aquí sólo se mira su tipo.
    let contents = unsafe { layer.contents() };
    contents.is_some().hash(hash);
    if let Some(contents) = contents {
        let images = layer_images()?;
        // SAFETY: cualquier objeto de Objective-C vale como `CFType` y `contents`
        // lo mantiene vivo.
        let contents = unsafe { &*Retained::as_ptr(&contents).cast::<CFType>() };
        if CFGetTypeID(Some(contents)) != images.type_id {
            return None;
        }
        // SAFETY: es del tipo que espera la función; la superficie que devuelve
        // (regla «Get») vive lo que `contents`.
        let surface = unsafe { (images.surface)(contents)?.as_ref() };
        // La semilla cambia cada vez que alguien pinta en la superficie.
        (surface.id(), surface.seed()).hash(hash);
    }
    let mask = layer.mask();
    mask.is_some().hash(hash);
    // SAFETY: lectura en el hilo de la capa; la lista retiene las capas.
    let sublayers = unsafe { layer.sublayers() };
    sublayers.as_ref().map_or(0, |list| list.count()).hash(hash);
    if let Some(mask) = mask {
        walk_layer(&mask, walk)?;
    }
    for sublayer in sublayers.iter().flatten() {
        walk_layer(&sublayer, walk)?;
    }
    Some(())
}

/// Dibuja una capa de un contexto de CoreAnimation en una superficie:
/// (puerto, contexto, capa, destino, x, y, transformación).
type RenderLayer = unsafe extern "C-unwind" fn(u32, u32, u64, &IOSurfaceRef, i32, i32, &CATransform3D);

/// Función privada de QuartzCore; la usa WebKit en iOS para sus instantáneas.
/// `None` si este macOS no la tiene.
fn render_layer() -> Option<RenderLayer> {
    static RENDER: LazyLock<Option<RenderLayer>> = LazyLock::new(|| {
        // SAFETY: nombre terminado en nulo; la función sólo se usa si existe y
        // con la firma que declara WebKit (QuartzCoreSPI.h).
        unsafe {
            let found = libc::dlsym(libc::RTLD_DEFAULT, c"CARenderServerRenderLayerWithTransform".as_ptr());
            std::mem::transmute::<*mut c_void, Option<RenderLayer>>(found)
        }
    });
    *RENDER
}

/// Identificador del contexto donde macOS compone `layer`.
fn context_id(layer: &CALayer) -> Option<u32> {
    // SAFETY: respondsToSelector: es de NSObject; los dos métodos privados sólo
    // se llaman si existen, con su firma (→ CAContext * y → uint32_t).
    unsafe {
        let known: bool = msg_send![layer, respondsToSelector: objc2::sel!(context)];
        let context: Option<Retained<AnyObject>> = if known { msg_send![layer, context] } else { None };
        let context = context?;
        let known: bool = msg_send![&*context, respondsToSelector: objc2::sel!(contextId)];
        let id: u32 = if known { msg_send![&*context, contextId] } else { 0 };
        (id != 0).then_some(id)
    }
}

/// La página tal y como la tiene compuesta macOS, igual que se vería en una
/// pantalla. Sólo lleva identificadores: vale desde cualquier hilo y, si la
/// página ya no existe, no dibuja nada.
#[derive(Clone, Copy, Debug)]
pub struct LiveView {
    context: u32,
    layer: u64,
}

impl LiveView {
    /// Dibuja la página en `buffer` (BGRA premultiplicado en sRGB), sin dejar
    /// nada de lo que hubiera. `false` si no se ha dibujado.
    pub fn draw(self, buffer: &mut PixelBufferMut) -> bool {
        let Some(render) = render_layer() else { return false };
        let Some(surface) = CVPixelBufferGetIOSurface(Some(buffer.raw())) else { return false };
        // La semilla cambia cada vez que alguien pinta en la superficie.
        let seed = surface.seed();
        // SAFETY: superficie válida y sin más dueños que `buffer`; el puerto 0 es
        // el del sistema y los identificadores los resuelve WindowServer.
        unsafe { render(0, self.context, self.layer, &surface, 0, 0, &CATransform3D::new_scale(1.0, 1.0, 1.0)) };
        surface.seed() != seed
    }
}

/// Lo que se sabe de una página mirando sus capas.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    /// Huella de lo que WebKit tiene pintado. Mientras no cambie, otra imagen
    /// sería igual. `None` si no se puede saber (animaciones, filtros, vídeos…).
    pub print: Option<u64>,
    /// `None` si hay capas que no saldrían (vídeos) o que no se conocen.
    pub live: Option<LiveView>,
    /// Una instantánea debería parecerse a `live`. No lo hace si hay algo animado
    /// o con cristal, que no lleva, ni en 3D: sale plano y por la cara que no es.
    pub comparable: bool,
}

impl WebPage {
    /// Crea la página (sin cargar nada) de `size` puntos. `user_script` se
    /// inyecta al final de cada documento. `on_snapshot` recibe cada instantánea
    /// (en el hilo principal), o `None` si falla.
    pub fn open(
        mtm: MainThreadMarker,
        (w, h): (f64, f64),
        user_script: Option<&str>,
        on_snapshot: impl Fn(Option<Retained<CGImage>>) + 'static,
    ) -> Self {
        let w = if w.is_finite() { w.clamp(1.0, 8192.0) } else { 1.0 };
        let h = if h.is_finite() { h.clamp(1.0, 8192.0) } else { 1.0 };
        let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h));
        autoreleasepool(|_| {
            // SAFETY: objetos de AppKit/WebKit creados y usados en el hilo principal
            // (`mtm`); los métodos privados sólo se llaman si existen, con su firma.
            unsafe {
                let config = WKWebViewConfiguration::new(mtm);
                config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
                // Fuera de pantalla WebKit pararía los temporizadores y las animaciones.
                config.preferences().setInactiveSchedulingPolicy(WKInactiveSchedulingPolicy::None);
                config.setMediaTypesRequiringUserActionForPlayback(WKAudiovisualMediaTypes::None);
                if let Some(source) = user_script {
                    let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                        WKUserScript::alloc(mtm),
                        &NSString::from_str(source),
                        WKUserScriptInjectionTime::AtDocumentEnd,
                        true,
                    );
                    config.userContentController().addUserScript(&script);
                }
                let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), rect, &config);
                let terminated = Arc::new(AtomicBool::new(false));
                let allowed_file_root = Arc::new(Mutex::new(None));
                let delegate = NavDelegate::new(mtm, terminated.clone(), allowed_file_root.clone());
                let nav_proto: &ProtocolObject<dyn WKNavigationDelegate> = ProtocolObject::from_ref(&*delegate);
                view.setNavigationDelegate(Some(nav_proto));
                // Fondo transparente: los overlays se componen sobre la escena.
                view.setValue_forKey(Some(&NSNumber::new_bool(false)), ns_string!("drawsBackground"));
                // La instantánea es a 1× (un píxel por punto): sin esto WebKit mantiene la
                // página a la escala de la pantalla (Retina 2×), con el cuádruple de
                // píxeles en memoria y en cada repintado para dar la misma imagen.
                let one_x = objc2::sel!(_setOverrideDeviceScaleFactor:);
                let overridden: bool = objc2::msg_send![&*view, respondsToSelector: one_x];
                if overridden {
                    let _: () = objc2::msg_send![&*view, _setOverrideDeviceScaleFactor: 1.0f64];
                }
                set_awake(&view, true);

                // Ventana sin bordes lejos de cualquier pantalla pero dentro del espacio de
                // coordenadas de 16 bits con signo de WindowServer ([-32768, 32767]).
                let frame = CGRect::new(CGPoint::new(-16000.0 - w, -16000.0 - h), CGSize::new(w, h));
                let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm),
                    frame,
                    NSWindowStyleMask::Borderless,
                    NSBackingStoreType::Buffered,
                    false,
                );
                window.setReleasedWhenClosed(false);
                window.setOpaque(false);
                window.setBackgroundColor(Some(&NSColor::clearColor()));
                window.setHasShadow(false);
                window.setIgnoresMouseEvents(true);
                window.setExcludedFromWindowsMenu(true);
                window.setSharingType(NSWindowSharingType::None);
                // En todos los escritorios: nunca queda «en otro Space» (y pausada).
                window.setCollectionBehavior(
                    NSWindowCollectionBehavior::Transient
                        | NSWindowCollectionBehavior::IgnoresCycle
                        | NSWindowCollectionBehavior::CanJoinAllSpaces,
                );
                // Al ocultar la app (⌘H) AppKit oculta todas sus ventanas: WebKit daba
                // la página por oculta, paraba requestAnimationFrame y el overlay se
                // congelaba en el directo.
                window.setCanHide(false);
                // Antes de poner la vista: WebKit pinta sus capas en el espacio de color
                // de la ventana (por defecto, el del monitor) y `LiveView` las da tal cual.
                window.setColorSpace(Some(&NSColorSpace::sRGBColorSpace()));
                window.setContentView(Some(&view));
                window.setFrame_display(frame, false);
                window.orderBack(None);

                // Instantáneas a 1×: el ancho se da en puntos y la pantalla puede ser Retina
                // (con la escala forzada a 1×, la página ya no lo es).
                let scale = if overridden { 1.0 } else { window.backingScaleFactor().max(1.0) };
                let snapshot = WKSnapshotConfiguration::new(mtm);
                snapshot.setRect(rect);
                snapshot.setAfterScreenUpdates(false);
                snapshot.setSnapshotWidth(Some(&NSNumber::new_f64(w / scale)));
                let dot = WKSnapshotConfiguration::new(mtm);
                dot.setRect(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(1.0, 1.0)));
                dot.setAfterScreenUpdates(false);

                // WebKit conserva el bloque hasta terminar la instantánea, incluso si se cierra la página.
                let completion = RcBlock::new(move |image: *mut NSImage, _error: *mut NSError| {
                    crate::from_system(|| {
                        let cg = image
                            .as_ref()
                            .and_then(|image| image.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None));
                        on_snapshot(cg);
                    })
                });
                Self {
                    window,
                    view,
                    _delegate: delegate,
                    terminated,
                    allowed_file_root,
                    one_x: overridden,
                    snapshot,
                    dot,
                    completion,
                }
            }
        })
    }

    /// Bandera activada cuando el proceso `WebContent` de la vista termina inesperadamente.
    pub fn terminated_flag(&self) -> Arc<AtomicBool> {
        self.terminated.clone()
    }

    /// Carga `url` (`file://` da acceso de lectura sólo a su subcarpeta dedicada, o al archivo si vive en una carpeta amplia). `false` si no es válida.
    pub fn load(&self, url: &str) -> bool {
        autoreleasepool(|_| {
            // SAFETY: vista válida en el hilo principal (los tipos no son Send);
            // se valida que la URL de archivo tenga ruta absoluta no vacía antes
            // de pasarla a WebKit (`fileURLWithPath:@""` devolvería nil y abortaría).
            unsafe {
                if is_file_url_prefix(url) {
                    let file = NSURL::URLWithString(&NSString::from_str(url)).or_else(|| {
                        let raw = &url[7..];
                        if raw.is_empty() || !Path::new(raw).is_absolute() {
                            return None;
                        }
                        Some(NSURL::fileURLWithPath_isDirectory(&NSString::from_str(raw), false))
                    });
                    let Some(file) = file else { return false };
                    if !is_local_file_url(&file) {
                        return false;
                    }
                    let Some(path) = file.path().map(|p| p.to_string()) else { return false };
                    let target = Path::new(&path);
                    if path.is_empty()
                        || !target.is_absolute()
                        || target.components().any(|c| matches!(c, std::path::Component::ParentDir))
                    {
                        return false;
                    }
                    let Ok(canon) = std::fs::canonicalize(target) else { return false };
                    if !canon.is_file() {
                        return false;
                    }
                    let Some(canon_str) = canon.to_str() else { return false };
                    let canon_file = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(canon_str), false);
                    let parent_dir = canon.parent().filter(|p| !is_sensitive_or_broad_dir(p));
                    let (access_url, root) = match parent_dir.and_then(|p| p.to_str().map(|s| (p, s))) {
                        Some((parent, parent_str)) => (
                            NSURL::fileURLWithPath_isDirectory(&NSString::from_str(parent_str), true),
                            parent.to_path_buf(),
                        ),
                        None => (canon_file.clone(), canon),
                    };
                    if let Ok(mut guard) = self.allowed_file_root.lock() {
                        *guard = Some(root);
                    }
                    // Los overlays se configuran con su consulta y su fragmento.
                    let page = with_query(&canon_file, &file);
                    self.view.loadFileURL_allowingReadAccessToURL(&page, &access_url);
                    true
                } else if let Some(nsurl) = NSURL::URLWithString(&NSString::from_str(url)) {
                    let Some(scheme) = nsurl.scheme().map(|s| s.to_string().to_ascii_lowercase()) else {
                        return false;
                    };
                    if !is_allowed_web_scheme(&scheme) {
                        return false;
                    }
                    if let Ok(mut guard) = self.allowed_file_root.lock() {
                        *guard = None;
                    }
                    self.view.loadRequest(&NSURLRequest::requestWithURL(&nsurl));
                    true
                } else {
                    false
                }
            }
        })
    }

    /// Despierta o duerme la página: dormida, WebKit la pausa del todo
    /// (temporizadores, animaciones, render) y no consume.
    pub fn set_awake(&self, awake: bool) {
        autoreleasepool(|_| {
            set_awake(&self.view, awake);
            // Fuera de pantalla la ventana no siempre cuenta como tapada: retirada,
            // WebKit pausa la página del todo.
            if awake {
                self.window.orderBack(None);
            } else {
                self.window.orderOut(None);
            }
        });
    }

    /// Mira las capas de la página: cuesta muy poco y no molesta a WebKit.
    pub fn look(&self) -> Look {
        autoreleasepool(|_| {
            let mut walk = Walk::new();
            let root = self.view.layer().filter(|root| walk_layer(root, &mut walk).is_some());
            let Some(root) = root else { return Look { print: None, live: None, comparable: false } };
            let live = self.one_x.then(|| Some(LiveView { context: context_id(&root)?, layer: walk.page? })).flatten();
            Look { print: walk.print(), live, comparable: !walk.moving && !walk.deep }
        })
    }

    /// Pide una instantánea; llega a `on_snapshot`.
    pub fn snapshot(&self) {
        // SAFETY: vista, configuración y bloque válidos; el bloque tiene la firma
        // que espera WebKit, que lo llama en el hilo principal.
        autoreleasepool(|_| unsafe {
            self.view.takeSnapshotWithConfiguration_completionHandler(Some(&self.snapshot), &self.completion)
        });
    }

    /// Comprueba que la página responde. Le pide un solo píxel, que apenas cuesta,
    /// y `answered` llega (en el hilo principal) cuando termina, salga o no.
    pub fn ping(&self, answered: impl Fn() + 'static) {
        let done = RcBlock::new(move |_: *mut NSImage, _: *mut NSError| crate::from_system(&answered));
        // SAFETY: como en `snapshot`; WebKit conserva el bloque hasta llamarlo.
        autoreleasepool(|_| unsafe { self.view.takeSnapshotWithConfiguration_completionHandler(Some(&self.dot), &done) });
    }

    /// Detiene la carga y cierra la ventana (lo mismo que soltarla).
    pub fn close(self) {}
}

impl Drop for WebPage {
    fn drop(&mut self) {
        autoreleasepool(|_| {
            // SAFETY: vista válida en el hilo principal (WebPage no es Send).
            // Cargar HTML vacío detiene audio y WebSockets aunque una instantánea
            // colgada mantenga retenida la vista unos segundos más.
            unsafe {
                self.view.setNavigationDelegate(None);
                self.view.stopLoading();
                self.view.configuration().userContentController().removeAllUserScripts();
                let _ = self.view.loadHTMLString_baseURL(ns_string!(""), None);
            }
            self.window.setContentView(None);
            self.window.orderOut(None);
            self.window.close();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_video::kCVPixelFormatType_32BGRA;
    use objc2_quartz_core::{CABasicAnimation, CAGradientLayer, CAMediaTiming, CAShapeLayer, CATransformLayer};

    #[test]
    fn local_overlays_keep_their_query_and_fragment() {
        let url = |text: &str| NSURL::URLWithString(&NSString::from_str(text)).unwrap();
        let file = NSURL::fileURLWithPath_isDirectory(&NSString::from_str("/tmp/mi overlay.html"), false);
        let loaded = |original: &str| with_query(&file, &url(original)).absoluteString().unwrap().to_string();
        assert_eq!(loaded("file:///tmp/mi%20overlay.html"), "file:///tmp/mi%20overlay.html");
        assert_eq!(
            loaded("file:///tmp/mi%20overlay.html?canal=midu%26dev&n=1#chat"),
            "file:///tmp/mi%20overlay.html?canal=midu%26dev&n=1#chat"
        );
    }

    fn walk(layer: &CALayer) -> Option<Walk> {
        let mut walk = Walk::new();
        walk_layer(layer, &mut walk)?;
        Some(walk)
    }

    fn print(layer: &CALayer) -> Option<u64> {
        walk(layer)?.print()
    }

    static CA_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Una capa con otra dentro (bajo cerrojo: CoreAnimation no garantiza
    /// inicialización concurrente de transacciones/animaciones entre hilos de test).
    fn tree() -> (std::sync::MutexGuard<'static, ()>, Retained<CALayer>, Retained<CALayer>) {
        let guard = CA_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (root, child) = (CALayer::new(), CALayer::new());
        root.addSublayer(&child);
        (guard, root, child)
    }

    #[test]
    fn the_fingerprint_follows_everything_a_layer_shows() {
        let (_guard, root, child) = tree();
        let mut last = print(&root).expect("capas conocidas");
        assert_eq!(print(&root), Some(last), "sin cambios es la misma");
        let color = |r, g| CGColor::new_generic_rgb(r, g, 0.0, 1.0);
        let changes: [(&str, &dyn Fn()); 14] = [
            ("posición", &|| child.setPosition(CGPoint::new(3.0, 4.0))),
            ("tamaño", &|| child.setBounds(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(10.0, 10.0)))),
            ("desplazamiento", &|| child.setBounds(CGRect::new(CGPoint::new(0.0, 5.0), CGSize::new(10.0, 10.0)))),
            ("giro", &|| child.setTransform(CATransform3D::new_rotation(1.0, 0.0, 0.0, 1.0))),
            ("perspectiva", &|| root.setSublayerTransform(CATransform3D::new_scale(2.0, 1.0, 1.0))),
            ("opacidad", &|| child.setOpacity(0.5)),
            ("fondo", &|| child.setBackgroundColor(Some(&color(1.0, 0.0)))),
            ("otro fondo", &|| child.setBackgroundColor(Some(&color(0.0, 1.0)))),
            ("borde", &|| child.setBorderWidth(2.0)),
            ("esquinas", &|| child.setCornerRadius(4.0)),
            ("recorte", &|| child.setMasksToBounds(true)),
            ("oculta", &|| child.setHidden(true)),
            // SAFETY: la máscara es una capa nueva, sin padre.
            ("máscara", &|| unsafe { child.setMask(Some(&CALayer::new())) }),
            ("capa nueva", &|| child.addSublayer(&CALayer::new())),
        ];
        for (what, change) in changes {
            change();
            let next = print(&root).expect(what);
            assert_ne!(next, last, "{what}");
            assert_eq!(print(&root), Some(next), "{what}: sin más cambios es la misma");
            last = next;
        }
    }

    /// Una instantánea no sirve para comprobar lo que está en 3D.
    #[test]
    fn perspective_is_noticed_but_keeps_its_fingerprint() {
        let (_guard, root, child) = tree();
        let cards = CATransformLayer::new();
        root.addSublayer(&cards);
        cards.addSublayer(&CALayer::new());
        child.setTransform(CATransform3D::new_rotation(0.3, 0.0, 0.0, 1.0));
        let flat = walk(&root).expect("capas conocidas");
        assert!(!flat.deep, "un giro en el plano");
        cards.setTransform(CATransform3D::new_rotation(0.3, 0.0, 1.0, 0.0));
        let deep = walk(&root).expect("capas conocidas");
        assert!(deep.deep && deep.print().is_some());
        assert_ne!(deep.print(), flat.print());
    }

    #[test]
    fn layers_that_can_change_on_their_own_have_no_fingerprint() {
        let (_guard, root, child) = tree();
        child.addSublayer(&CAShapeLayer::new());
        assert_eq!(print(&root), None, "lo suyo no está en la huella");
        assert!(walk(&root).is_some(), "pero se dibuja");
        child.addSublayer(&CAGradientLayer::new());
        assert!(walk(&root).is_none(), "capa desconocida");

        let (root, child) = (CALayer::new(), CALayer::new());
        root.addSublayer(&child);
        let animation = CABasicAnimation::animationWithKeyPath(Some(ns_string!("opacity")));
        animation.setDuration(60.0);
        child.addAnimation_forKey(&animation, Some(ns_string!("prueba")));
        assert_eq!(print(&root), None, "animación");
        assert!(walk(&root).is_some(), "animada, pero de capas conocidas");
        // Lo que venga después de la animación también se mira.
        let unknown = CAGradientLayer::new();
        root.addSublayer(&unknown);
        assert!(walk(&root).is_none(), "animación y capa desconocida");
        unknown.removeFromSuperlayer();
        child.removeAllAnimations();
        assert!(print(&root).is_some());

        // SAFETY: `contents` admite cualquier objeto.
        unsafe { child.setContents(Some(ns_string!("otra cosa"))) };
        assert_eq!(print(&root), None, "contenido desconocido");

        let (root, child) = (CALayer::new(), CALayer::new());
        root.addSublayer(&child);
        for _ in 0..MAX_LAYERS {
            child.addSublayer(&CALayer::new());
        }
        assert_eq!(print(&root), None, "demasiadas capas");
    }

    #[test]
    fn painting_on_the_surface_of_a_layer_changes_the_fingerprint() {
        // SAFETY: nombre terminado en nulo; firma `CAIOSurfaceRef CAIOSurfaceCreate(IOSurfaceRef)`.
        let create = unsafe {
            let found = libc::dlsym(libc::RTLD_DEFAULT, c"CAIOSurfaceCreate".as_ptr());
            std::mem::transmute::<*mut c_void, Option<unsafe extern "C-unwind" fn(&IOSurfaceRef) -> *mut AnyObject>>(found)
        };
        let (Some(create), Some(_)) = (create, layer_images()) else { return };
        let pool = crate::cv::BufferPool::new(64, 64, kCVPixelFormatType_32BGRA, crate::cv::ColorMatrix::Bt709).unwrap();
        let buffer = pool.next_mut().unwrap().into_shared();
        let surface = CVPixelBufferGetIOSurface(Some(&buffer.0)).unwrap();
        let (_guard, root, child) = tree();
        // SAFETY: superficie válida; el resultado (+1) lo retiene la capa.
        unsafe {
            let contents = Retained::from_raw(create(&surface)).unwrap();
            child.setContents(Some(&contents));
        }
        let blank = print(&root).expect("superficie de WebKit");
        assert_eq!(print(&root), Some(blank));
        let mut seed = 0;
        // SAFETY: se bloquea y desbloquea la misma superficie, como para escribir en ella.
        unsafe {
            surface.lock(objc2_io_surface::IOSurfaceLockOptions::empty(), &mut seed);
            surface.unlock(objc2_io_surface::IOSurfaceLockOptions::empty(), &mut seed);
        }
        assert_ne!(print(&root), Some(blank));
    }

    #[test]
    fn navigation_policy_helpers_restrict_schemes_and_local_roots() {
        assert!(is_allowed_web_scheme("https"));
        assert!(is_allowed_web_scheme("http"));
        assert!(is_allowed_web_scheme("data"));
        assert!(is_allowed_web_scheme("about"));
        assert!(is_allowed_web_scheme("blob"));
        assert!(!is_allowed_web_scheme("file"));
        assert!(!is_allowed_web_scheme("smb"));
        assert!(!is_allowed_web_scheme("javascript"));

        assert!(is_file_url_prefix("file:///tmp/a.html"));
        assert!(is_file_url_prefix("FILE:///tmp/a.html"));
        assert!(!is_file_url_prefix("áááá://x"));
        assert!(!is_file_url_prefix("https://example.com"));

        assert!(is_sensitive_or_broad_dir(Path::new("/")));
        assert!(is_sensitive_or_broad_dir(Path::new("/tmp")));
        assert!(is_sensitive_or_broad_dir(Path::new("/etc")));
        assert!(is_sensitive_or_broad_dir(Path::new("/System/Library")));
        assert!(!is_sensitive_or_broad_dir(Path::new("/tmp/my-overlay")));
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            assert!(is_sensitive_or_broad_dir(&home.join("Library/Application Support/Midulive")));
            assert!(is_sensitive_or_broad_dir(&home.join(".ssh")));
            assert!(!is_sensitive_or_broad_dir(&home.join("Desktop/my-overlay")));
        }

        assert!(!file_path_allowed(None, Path::new("/etc/passwd")));
        assert!(file_path_allowed(Some(Path::new("/tmp/overlay")), Path::new("/tmp/overlay/style.css")));
        assert!(!file_path_allowed(Some(Path::new("/tmp/overlay")), Path::new("/tmp/overlay/../secret")));
        assert!(!file_path_allowed(Some(Path::new("/tmp/overlay")), Path::new("/etc/passwd")));
    }
}
