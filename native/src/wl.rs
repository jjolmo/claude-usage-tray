//! Backend Wayland propio: el panel es una superficie layer-shell (la usa KWin
//! para sus propios popups), así podemos colocarla junto al icono de la bandeja
//! sin Xwayland. Slint pinta por software en un buffer wl_shm.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use calloop::{channel, EventLoop};
use calloop_wayland_source::WaylandSource;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{EventLoopProxy, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{LogicalPosition, PhysicalSize, PlatformError};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_registry,
    dispatch2::Dispatch2,
    globals::GlobalData,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{cursor_shape::CursorShapeManager, PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use smithay_client_toolkit::reexports::client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, Proxy, QueueHandle,
};
use smithay_client_toolkit::reexports::protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1};
use smithay_client_toolkit::reexports::protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use smithay_client_toolkit::reexports::protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};

const MARGIN: i32 = 8;
const BTN_LEFT: u32 = 0x110;

pub enum Cmd {
    Show(Option<(i32, i32)>),
    Hide,
}

thread_local! {
    static CMDS: RefCell<Vec<Cmd>> = const { RefCell::new(Vec::new()) };
    static VISIBLE: RefCell<bool> = const { RefCell::new(false) };
    static LAST_FOCUS_HIDE: RefCell<Option<Instant>> = const { RefCell::new(None) };
}

pub fn push(cmd: Cmd) {
    CMDS.with(|c| c.borrow_mut().push(cmd));
}

pub fn is_visible() -> bool {
    VISIBLE.with(|v| *v.borrow())
}

/// True si el panel se acaba de cerrar por perder el foco (el clic en el icono
/// que lo cierra llega después del "leave"): así el toggle no lo reabre.
pub fn just_hidden_by_focus() -> bool {
    LAST_FOCUS_HIDE.with(|l| l.borrow().is_some_and(|t| t.elapsed() < Duration::from_millis(400)))
}

type Job = Box<dyn FnOnce() + Send>;

struct Proxy_(Mutex<channel::Sender<Job>>);

impl EventLoopProxy for Proxy_ {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        std::process::exit(0);
    }
    fn invoke_from_event_loop(&self, event: Job) -> Result<(), slint::EventLoopError> {
        self.0.lock().unwrap().send(event).map_err(|_| slint::EventLoopError::EventLoopTerminated)
    }
}

struct WlPlatform {
    window: Rc<MinimalSoftwareWindow>,
    tx: channel::Sender<Job>,
    start: Instant,
}

impl Platform for WlPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy_(Mutex::new(self.tx.clone()))))
    }
}

/// Datos de usuario para los objetos de protocolo sin eventos que nos importen.
struct Nop;
impl Dispatch2<WpViewporter, State> for Nop {
    fn event(&self, _: &mut State, _: &WpViewporter, _: <WpViewporter as Proxy>::Event, _: &Connection, _: &QueueHandle<State>) {}
}
impl Dispatch2<WpViewport, State> for Nop {
    fn event(&self, _: &mut State, _: &WpViewport, _: <WpViewport as Proxy>::Event, _: &Connection, _: &QueueHandle<State>) {}
}
impl Dispatch2<WpFractionalScaleManagerV1, State> for Nop {
    fn event(&self, _: &mut State, _: &WpFractionalScaleManagerV1, _: <WpFractionalScaleManagerV1 as Proxy>::Event, _: &Connection, _: &QueueHandle<State>) {}
}
impl Dispatch2<WpFractionalScaleV1, State> for Nop {
    fn event(&self, st: &mut State, _: &WpFractionalScaleV1, ev: wp_fractional_scale_v1::Event, _: &Connection, _: &QueueHandle<State>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            let s = scale as f32 / 120.0;
            if (s - st.scale).abs() > 0.001 {
                st.scale = s;
                st.apply_size();
            }
        }
    }
}

struct Shown {
    layer: LayerSurface,
    viewport: Option<WpViewport>,
    fractional: Option<WpFractionalScaleV1>,
    configured: bool,
}

struct State {
    registry: RegistryState,
    seat: SeatState,
    output: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    pool: SlotPool,
    viewporter: Option<WpViewporter>,
    fractional_mgr: Option<WpFractionalScaleManagerV1>,
    cursor_mgr: Option<CursorShapeManager>,
    cursor_dev: Option<WpCursorShapeDeviceV1>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    pointer_pos: LogicalPosition,

    window: Rc<MinimalSoftwareWindow>,
    height_fn: Box<dyn Fn() -> f32>,
    width: f32,
    height: f32,
    scale: f32,
    pixels: Vec<PremultipliedRgbaColor>,
    shown: Option<Shown>,
    qh: QueueHandle<State>,
}

pub struct WlApp {
    event_loop: EventLoop<'static, State>,
    state: State,
}

/// Conecta con Wayland y registra la plataforma de Slint. None si no hay Wayland
/// o el compositor no tiene layer-shell (entonces se usa el backend winit).
pub fn init() -> Option<WlApp> {
    std::env::var_os("WAYLAND_DISPLAY")?;
    let conn = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).ok()?;
    let qh = queue.handle();
    let layer_shell = LayerShell::bind(&globals, &qh).ok()?;
    let compositor = CompositorState::bind(&globals, &qh).ok()?;
    let shm = Shm::bind(&globals, &qh).ok()?;
    let pool = SlotPool::new(280 * 200 * 4, &shm).ok()?;

    let event_loop: EventLoop<'static, State> = EventLoop::try_new().ok()?;
    let (tx, rx) = channel::channel::<Job>();
    event_loop
        .handle()
        .insert_source(rx, |ev, _, _| {
            if let channel::Event::Msg(f) = ev {
                f();
            }
        })
        .ok()?;

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(WlPlatform { window: window.clone(), tx, start: Instant::now() })).ok()?;

    let state = State {
        registry: RegistryState::new(&globals),
        seat: SeatState::new(&globals, &qh),
        output: OutputState::new(&globals, &qh),
        compositor,
        layer_shell,
        shm,
        pool,
        viewporter: globals.bind::<WpViewporter, State, Nop>(&qh, 1..=1, Nop).ok(),
        fractional_mgr: globals.bind::<WpFractionalScaleManagerV1, State, Nop>(&qh, 1..=1, Nop).ok(),
        cursor_mgr: CursorShapeManager::bind(&globals, &qh).ok(),
        cursor_dev: None,
        keyboard: None,
        pointer: None,
        pointer_pos: LogicalPosition::new(0.0, 0.0),
        window,
        height_fn: Box::new(|| 160.0),
        width: 280.0,
        height: 160.0,
        scale: 1.0,
        pixels: Vec::new(),
        shown: None,
        qh,
    };
    let mut state = state;
    // Dos idas y vueltas: salidas (tamaño de pantalla) y asientos ya conocidos.
    queue.roundtrip(&mut state).ok()?;
    queue.roundtrip(&mut state).ok()?;
    WaylandSource::new(conn, queue).insert(event_loop.handle()).ok()?;
    Some(WlApp { event_loop, state })
}

impl WlApp {
    /// `height_fn` devuelve el alto lógico que pide el contenido.
    pub fn run(mut self, width: f32, height_fn: impl Fn() -> f32 + 'static) -> ! {
        self.state.width = width;
        self.state.height_fn = Box::new(height_fn);
        loop {
            slint::platform::update_timers_and_animations();
            let cmds: Vec<Cmd> = CMDS.with(|c| c.borrow_mut().drain(..).collect());
            for cmd in cmds {
                match cmd {
                    Cmd::Show(pos) => self.state.show(pos),
                    Cmd::Hide => self.state.hide(),
                }
            }
            self.state.fit();
            self.state.render();
            let pending = CMDS.with(|c| !c.borrow().is_empty());
            let timeout = if pending {
                Some(Duration::ZERO)
            } else if self.state.shown.is_some() && self.state.window.has_active_animations() {
                Some(Duration::from_millis(16))
            } else {
                slint::platform::duration_until_next_timer_update()
            };
            if self.event_loop.dispatch(timeout, &mut self.state).is_err() {
                std::process::exit(1);
            }
        }
    }
}

impl State {
    /// Tamaño lógico de la pantalla y su escala (físico / lógico).
    fn screen(&self) -> ((i32, i32), f32) {
        let info = self.output.outputs().next().and_then(|o| self.output.info(&o));
        let logical = info.as_ref().and_then(|i| i.logical_size).unwrap_or((1920, 1080));
        let physical = info
            .as_ref()
            .and_then(|i| i.modes.iter().find(|m| m.current).map(|m| m.dimensions))
            .unwrap_or(logical);
        let scale = if logical.0 > 0 { physical.0 as f32 / logical.0 as f32 } else { 1.0 };
        (logical, (scale * 8.0).round() / 8.0)
    }

    fn show(&mut self, pos: Option<(i32, i32)>) {
        self.hide_inner();
        self.height = (self.height_fn)().ceil().max(40.0);
        let ((sw, sh), out_scale) = self.screen();
        if self.fractional_mgr.is_none() || self.scale == 1.0 {
            self.scale = out_scale; // primer fotograma ya a la escala buena
        }
        let (w, h) = (self.width as i32, self.height as i32);

        // KDE manda la posición del icono en Activate(x, y) en píxeles físicos.
        let (anchor_top, left) = match pos {
            Some((x, y)) if x > 0 || y > 0 => {
                let (x, y) = ((x as f32 / out_scale) as i32, (y as f32 / out_scale) as i32);
                (y < sh / 2, x - w / 2)
            }
            _ => (false, sw - w - MARGIN),
        };
        let left = left.clamp(MARGIN, (sw - w - MARGIN).max(MARGIN));
        if std::env::var_os("CLAUDE_USAGE_DEBUG").is_some() {
            eprintln!("show pos={pos:?} screen={sw}x{sh} size={w}x{h} left={left} top={anchor_top} scale={}", self.scale);
        }

        let surface = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Overlay, Some("claude-usage"), None);
        let vertical = if anchor_top { Anchor::TOP } else { Anchor::BOTTOM };
        layer.set_anchor(vertical | Anchor::LEFT);
        layer.set_margin(MARGIN, 0, MARGIN, left);
        layer.set_size(w as u32, h as u32);
        layer.set_exclusive_zone(0);
        layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(layer.wl_surface(), &self.qh, Nop));
        let fractional = self.fractional_mgr.as_ref().map(|m| m.get_fractional_scale(layer.wl_surface(), &self.qh, Nop));
        layer.commit();
        self.shown = Some(Shown { layer, viewport, fractional, configured: false });
        VISIBLE.with(|v| *v.borrow_mut() = true);
        self.apply_size();
    }

    fn hide_inner(&mut self) {
        if let Some(s) = self.shown.take() {
            if let Some(v) = s.viewport {
                v.destroy();
            }
            if let Some(f) = s.fractional {
                f.destroy();
            }
            drop(s.layer);
        }
        VISIBLE.with(|v| *v.borrow_mut() = false);
        // Suelta el buffer de píxeles: con el panel oculto no ocupa nada.
        self.pixels = Vec::new();
    }

    fn hide(&mut self) {
        self.hide_inner();
        self.window.dispatch_event(WindowEvent::PointerExited);
    }

    /// Follows the content's height while shown (data can arrive after opening).
    fn fit(&mut self) {
        let Some(s) = &self.shown else { return };
        let h = (self.height_fn)().ceil().max(40.0);
        if (h - self.height).abs() < 0.5 {
            return;
        }
        self.height = h;
        s.layer.set_size(self.width as u32, h as u32);
        s.layer.commit();
        self.apply_size();
    }

    fn physical(&self) -> (u32, u32) {
        ((self.width * self.scale).round() as u32, (self.height * self.scale).round() as u32)
    }

    fn apply_size(&mut self) {
        self.window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: self.scale });
        let (pw, ph) = self.physical();
        self.window.set_size(PhysicalSize::new(pw, ph));
        self.window.request_redraw();
    }

    fn render(&mut self) {
        let Some(shown) = &self.shown else { return };
        if !shown.configured {
            return;
        }
        let (pw, ph) = self.physical();
        let n = (pw * ph) as usize;
        if self.pixels.len() != n {
            self.pixels = vec![PremultipliedRgbaColor::default(); n];
        }
        let pixels = &mut self.pixels;
        let drawn = self.window.draw_if_needed(|r| {
            pixels.fill(PremultipliedRgbaColor::default());
            r.render(pixels, pw as usize);
        });
        if !drawn {
            return;
        }
        let stride = pw as i32 * 4;
        let Ok((buffer, canvas)) = self.pool.create_buffer(pw as i32, ph as i32, stride, wl_shm::Format::Argb8888) else {
            return;
        };
        for (dst, p) in canvas.chunks_exact_mut(4).zip(self.pixels.iter()) {
            dst.copy_from_slice(&[p.blue, p.green, p.red, p.alpha]);
        }
        let surface = shown.layer.wl_surface();
        if let Some(vp) = &shown.viewport {
            vp.set_destination(self.width as i32, self.height as i32);
        } else {
            surface.set_buffer_scale(self.scale.round().max(1.0) as i32);
        }
        surface.damage_buffer(0, 0, pw as i32, ph as i32);
        let _ = buffer.attach_to(surface);
        shown.layer.commit();
    }

    fn is_ours(&self, surface: &wl_surface::WlSurface) -> bool {
        self.shown.as_ref().is_some_and(|s| s.layer.wl_surface() == surface)
    }
}

impl CompositorHandler for State {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, s: &wl_surface::WlSurface, f: i32) {
        // Solo si no hay escala fraccionaria (compositores antiguos).
        if self.fractional_mgr.is_none() && self.is_ours(s) {
            self.scale = f as f32;
            self.apply_size();
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.hide();
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, _: LayerSurfaceConfigure, _: u32) {
        if let Some(s) = &mut self.shown {
            if &s.layer == layer {
                s.configured = true;
                self.window.request_redraw();
            }
        }
    }
}

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat.get_keyboard(qh, &seat, None).ok();
        }
        if cap == Capability::Pointer && self.pointer.is_none() {
            if let Ok(p) = self.seat.get_pointer(qh, &seat) {
                self.cursor_dev = self.cursor_mgr.as_ref().map(|m| m.get_shape_device(&p, qh));
                self.pointer = Some(p);
            }
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
        if cap == Capability::Pointer {
            if let Some(d) = self.cursor_dev.take() {
                d.destroy();
            }
            if let Some(p) = self.pointer.take() {
                p.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for State {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, _: u32) {
        // Clic fuera del panel: se oculta, como un popup de Plasma.
        if self.is_ours(surface) && std::env::var_os("CLAUDE_USAGE_NO_AUTOHIDE").is_none() {
            LAST_FOCUS_HIDE.with(|l| *l.borrow_mut() = Some(Instant::now()));
            self.hide();
        }
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, ev: KeyEvent) {
        if ev.keysym == Keysym::Escape {
            self.hide();
        }
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: Modifiers, _: RawModifiers, _: u32) {}
}

impl PointerHandler for State {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for ev in events {
            if !self.is_ours(&ev.surface) {
                continue;
            }
            let position = LogicalPosition::new(ev.position.0 as f32, ev.position.1 as f32);
            match ev.kind {
                PointerEventKind::Enter { serial } => {
                    if let Some(d) = &self.cursor_dev {
                        d.set_shape(serial, Shape::Default);
                    }
                    self.pointer_pos = position;
                    self.window.dispatch_event(WindowEvent::PointerMoved { position });
                }
                PointerEventKind::Leave { .. } => self.window.dispatch_event(WindowEvent::PointerExited),
                PointerEventKind::Motion { .. } => {
                    self.pointer_pos = position;
                    self.window.dispatch_event(WindowEvent::PointerMoved { position });
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    self.window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                    self.window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_registry!(State);

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_dispatch2!(State);

#[allow(dead_code)]
fn _assert(_: GlobalData) {}
