//! A layer-shell surface on Lumen with glass behind it, driven by a `Widget`.

use std::time::Duration;

use calloop::{
    timer::{TimeoutAction, Timer},
    EventLoop, LoopHandle,
};
use calloop_wayland_source::WaylandSource;
use lumen_protocols::client::{
    lumen_glass_manager_v1::LumenGlassManagerV1,
    lumen_glass_v1::{LumenGlassV1, Material},
    lumen_shell_v1::{self, LumenShellV1},
};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    data_device_manager::{
        data_device::{DataDevice, DataDeviceHandler},
        data_offer::{DataOfferHandler, DragOffer},
        DataDeviceManagerState,
    },
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell, XdgSurface,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use wayland_client::{
    globals::{registry_queue_init, GlobalList},
    protocol::{wl_data_device, wl_data_device_manager::DndAction, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, Dispatch, Proxy, QueueHandle,
};

use crate::ui::Canvas;

#[derive(Debug, Clone)]
pub struct Toplevel {
    pub id: u32,
    pub app_id: String,
    pub title: String,
}

pub use lumen_protocols::client::lumen_shell_v1::Action;

/// What lumen_shell_v1 told us.
#[derive(Debug, Default, Clone)]
pub struct ShellModel {
    pub toplevels: Vec<Toplevel>,
    pub active: u32,
    /// How bright the scene behind this surface's glass is (0–255), when the compositor says.
    pub backdrop: Option<u8>,
}

impl ShellModel {
    pub fn active(&self) -> Option<&Toplevel> {
        self.toplevels.iter().find(|t| t.id == self.active)
    }
}

pub struct Spec {
    pub namespace: &'static str,
    pub layer: Layer,
    pub anchor: Anchor,
    /// top, right, bottom, left
    pub margin: (i32, i32, i32, i32),
    pub exclusive_zone: i32,
    /// Takes the keyboard while shown (launcher, popovers).
    pub keyboard: bool,
}

/// How the pointer plays on a glass region (see [`Widget::glass_live`]).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Live {
    /// Hover, press (0..1) and the light point in px from the region's corner (v7).
    pub interact: Option<[f32; 4]>,
    /// Release shimmer progress 0..1, 0 = none (v8).
    pub shimmer: f32,
    /// Glass group, 0 = none (v8).
    pub group: u32,
}

pub struct GlassRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub radius: u32,
    pub material: Material,
    /// 0..1; regions fading in or out.
    pub alpha: f32,
}

impl GlassRect {
    /// A fully drawn region.
    pub fn new(x: i32, y: i32, w: i32, h: i32, radius: u32, material: Material) -> Self {
        GlassRect { x, y, w, h, radius, material, alpha: 1.0 }
    }
}

/// Lets a widget act on the shell.
pub struct Ctl<'a> {
    shell: Option<&'a LumenShellV1>,
    exit: std::cell::Cell<bool>,
    minimize: std::cell::Cell<bool>,
}

impl Ctl<'_> {
    pub fn activate(&self, id: u32) {
        if let Some(s) = self.shell {
            s.activate(id);
        }
    }

    /// A menu-bar command for window `id` (needs a compositor with lumen_shell_v1 v3).
    pub fn window_action(&self, id: u32, action: Action) {
        if let Some(s) = self.shell.filter(|s| s.version() >= 3) {
            s.window_action(id, action);
        }
    }

    /// Close this client (launchers, popovers).
    pub fn exit(&self) {
        self.exit.set(true);
    }

    /// Minimise this window (apps run with `Widget::window`).
    pub fn minimize(&self) {
        self.minimize.set(true);
    }
}

pub trait Widget: Sized + 'static {
    fn spec(&self) -> Spec;
    /// Run as an ordinary window (title, app id) instead of a layer surface: in the dock, Alt+Tab
    /// and movable. Draws its own window buttons (no title bar from the compositor).
    fn window(&self) -> Option<(&'static str, &'static str)> {
        None
    }
    /// A press at (x, y) moves the window (its sidebar or toolbar).
    fn grab(&self, _x: f64, _y: f64) -> bool {
        false
    }
    /// Wanted size in logical px; 0 = fill the anchored span.
    fn size(&self, shell: &ShellModel) -> (u32, u32);
    fn draw(&mut self, canvas: &mut Canvas, shell: &ShellModel, w: u32, h: u32);
    fn glass(&self, shell: &ShellModel, w: u32, h: u32) -> Vec<GlassRect>;
    /// The glass with how the pointer interacts with each region (lumen_glass_v1 v7/v8); by
    /// default none does.
    fn glass_live(&self, shell: &ShellModel, w: u32, h: u32) -> Vec<(GlassRect, Live)> {
        self.glass(shell, w, h).into_iter().map(|r| (r, Live::default())).collect()
    }
    /// Dock icons: (window id, x, y, w, h) in surface coordinates, for the minimise animation.
    fn icon_rects(&self, _shell: &ShellModel) -> Vec<(u32, i32, i32, i32, i32)> {
        Vec::new()
    }
    fn click(&mut self, _x: f64, _y: f64, _shell: &ShellModel, _ctl: &Ctl) {}
    /// Right button released at (x, y).
    fn right_click(&mut self, _x: f64, _y: f64, _shell: &ShellModel, _ctl: &Ctl) {}
    /// Left button went down. Returns whether to redraw.
    fn press(&mut self, _x: f64, _y: f64, _shell: &ShellModel) -> bool {
        false
    }
    /// Wheel or two-finger scroll: `dy` in logical px (positive: content moves up). Returns
    /// whether to redraw.
    fn scroll(&mut self, _dy: f64, _shell: &ShellModel) -> bool {
        false
    }
    /// Pointer moved with the left button held. Returns whether to redraw.
    fn drag(&mut self, _x: f64, _y: f64, _shell: &ShellModel) -> bool {
        false
    }
    /// Pointer moved (None: left). Returns whether to redraw.
    fn hover(&mut self, _pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        false
    }
    /// Every second. Returns whether to redraw.
    fn tick(&mut self) -> bool {
        false
    }
    /// A key was pressed (or repeats). Returns whether to redraw.
    fn key(&mut self, _event: &KeyEvent, _mods: &Modifiers, _shell: &ShellModel, _ctl: &Ctl) -> bool {
        false
    }
    /// The keyboard went elsewhere.
    fn keyboard_left(&mut self, _ctl: &Ctl) {}
    /// Where the surface takes pointer input (x, y, w, h); None = everywhere.
    fn input(&self, _shell: &ShellModel, _w: u32, _h: u32) -> Option<Vec<(i32, i32, i32, i32)>> {
        None
    }
    /// Asked to go away: start an exit animation and return true to be kept until
    /// `animating()` turns false (keyboard and pointer are given up at once), or false to go now.
    fn leave(&mut self) -> bool {
        false
    }
    /// True while something moves: the widget is then redrawn about 60 times a second.
    /// What changed since the last frame (logical rects); None = everything. The buffer is
    /// still drawn whole: this only tells the compositor what to upload again.
    fn damage(&self) -> Option<Vec<(f32, f32, f32, f32)>> {
        None
    }

    fn animating(&self) -> bool {
        false
    }
    /// Takes files dragged onto it (drag and drop): `drag_over` follows the drag (None: it
    /// left), `dropped` gets the files' URIs where they were let go.
    fn accepts_drops(&self) -> bool {
        false
    }
    fn drag_over(&mut self, _pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        false
    }
    fn dropped(&mut self, _x: f64, _y: f64, _uris: Vec<String>, _shell: &ShellModel, _ctl: &Ctl) {}
}

pub struct App<W: Widget> {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    layer: Surf,
    glass: Option<LumenGlassV1>,
    seat: Option<wl_seat::WlSeat>,
    shell: Option<LumenShellV1>,
    /// Icon rects last sent, to send only changes.
    icon_rects: Vec<(u32, i32, i32, i32, i32)>,
    compositor: CompositorState,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    data_manager: Option<DataDeviceManagerState>,
    data_device: Option<DataDevice>,
    /// Where a drag is over this surface.
    drag_at: Option<(f64, f64)>,
    /// Dropped files, read on a thread: (x, y, uris).
    drops: (std::sync::mpsc::Sender<(f64, f64, Vec<String>)>, std::sync::mpsc::Receiver<(f64, f64, Vec<String>)>),
    conn: Connection,
    mods: Modifiers,
    wants_keyboard: bool,

    model: ShellModel,
    widget: W,
    size: (u32, u32),
    asked: (u32, u32),
    /// LUMEN_DRAW_PROFILE: since when, and draw times this second.
    prof: Option<(std::time::Instant, Vec<f64>)>,
    /// The size of the last buffer drawn.
    last_buffer: (i32, i32),
    scale: i32,
    configured: bool,
    dirty: bool,
    /// Left button held on this surface.
    pressed: bool,
    /// Playing the exit animation; input is ignored and further exits wait for it.
    leaving: bool,
    /// A frame callback is outstanding: the next draw waits for it (one draw per frame, not
    /// one per pointer event). Sent at the instant given, to recover if it never comes.
    frame_pending: Option<std::time::Instant>,
    pub exit: bool,
    /// An exit was asked for; handled in the loop (it may animate first).
    want_exit: bool,
}

/// A layer surface (shell parts) or an xdg window (Settings).
enum Surf {
    Layer(LayerSurface),
    Window(Window),
}

impl Surf {
    fn wl_surface(&self) -> &wl_surface::WlSurface {
        match self {
            Surf::Layer(l) => l.wl_surface(),
            Surf::Window(w) => w.wl_surface(),
        }
    }
    fn commit(&self) {
        match self {
            Surf::Layer(l) => l.commit(),
            Surf::Window(w) => w.commit(),
        }
    }
    fn set_size(&self, w: u32, h: u32) {
        match self {
            Surf::Layer(l) => l.set_size(w, h),
            Surf::Window(win) => {
                win.set_min_size(Some((w, h)));
                win.set_max_size(Some((w, h)));
                win.xdg_surface().set_window_geometry(0, 0, w as i32, h as i32);
            }
        }
    }
    fn set_keyboard_interactivity(&self, k: KeyboardInteractivity) {
        if let Surf::Layer(l) = self {
            l.set_keyboard_interactivity(k);
        }
    }
}

/// Prints `msg` when LUMEN_SHELL_DEBUG is set.
fn debug(msg: &str) {
    if std::env::var_os("LUMEN_SHELL_DEBUG").is_some() {
        eprintln!("[{}] {msg}", std::env::args().next().unwrap_or_default());
    }
}

pub fn run<W: Widget>(widget: W) -> Result<(), Box<dyn std::error::Error>> {
    run_with(widget, |_| Ok(()))
}

impl<W: Widget> App<W> {
    pub fn widget_mut(&mut self) -> &mut W {
        &mut self.widget
    }

    /// Redraw (and resize if the widget wants another size) after this dispatch.
    pub fn redraw(&mut self) {
        self.dirty = true;
    }
}

/// Like `run`, with `setup` adding event sources (D-Bus, channels) that can reach the widget
/// through `App::widget_mut` and ask for a redraw with `App::redraw`.
pub fn run_with<W: Widget>(
    widget: W,
    setup: impl FnOnce(&LoopHandle<'static, App<W>>) -> Result<(), Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::connect_to_env()?;
    let (globals, event_queue) = registry_queue_init::<App<W>>(&conn)?;
    let qh = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &qh)?;
    let layer_shell = LayerShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let glass_manager: Option<LumenGlassManagerV1> = bind(&globals, &qh);
    let shell: Option<LumenShellV1> = bind(&globals, &qh);
    if glass_manager.is_none() {
        eprintln!("{}: no lumen_glass_manager_v1, drawing without glass", widget.spec().namespace);
    }

    let spec = widget.spec();
    let surface = compositor.create_surface(&qh);
    let glass = glass_manager.as_ref().map(|m| m.get_glass(&surface, &qh, ()));
    // LUMEN_OUTPUT=NAME: on that output (the compositor starts a menu bar per extra display, and
    // popovers opened from it inherit the variable); otherwise wherever the compositor puts it.
    let output = std::env::var("LUMEN_OUTPUT").ok().and_then(|n| output_named(&conn, &globals, &n));
    let model = ShellModel::default();
    let asked = widget.size(&model);
    let layer = if let Some((title, app_id)) = widget.window() {
        let xdg = XdgShell::bind(&globals, &qh)?;
        let w = xdg.create_window(surface, WindowDecorations::RequestClient, &qh);
        w.set_title(title);
        w.set_app_id(app_id);
        let l = Surf::Window(w);
        l.set_size(asked.0, asked.1);
        l
    } else {
        let layer = layer_shell.create_layer_surface(&qh, surface, spec.layer, Some(spec.namespace), output.as_ref());
        layer.set_anchor(spec.anchor);
        layer.set_margin(spec.margin.0, spec.margin.1, spec.margin.2, spec.margin.3);
        layer.set_exclusive_zone(spec.exclusive_zone);
        layer.set_keyboard_interactivity(if spec.keyboard { KeyboardInteractivity::Exclusive } else { KeyboardInteractivity::None });
        layer.set_size(asked.0, asked.1);
        Surf::Layer(layer)
    };
    layer.commit();

    let pool = SlotPool::new(1024 * 64 * 4, &shm)?;
    let mut app = App {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        shm,
        pool,
        layer,
        glass,
        seat: None,
        shell,
        icon_rects: Vec::new(),
        compositor,
        pointer: None,
        keyboard: None,
        data_manager: widget.accepts_drops().then(|| DataDeviceManagerState::bind(&globals, &qh).ok()).flatten(),
        data_device: None,
        drag_at: None,
        drops: std::sync::mpsc::channel(),
        conn: conn.clone(),
        mods: Modifiers::default(),
        wants_keyboard: spec.keyboard,
        model,
        widget,
        size: (0, 0),
        asked,
        prof: None,
        last_buffer: (0, 0),
        scale: 1,
        configured: false,
        dirty: false,
        pressed: false,
        leaving: false,
        frame_pending: None,
        exit: false,
        want_exit: false,
    };

    let mut event_loop: EventLoop<'static, App<W>> = EventLoop::try_new()?;
    let handle: LoopHandle<'static, App<W>> = event_loop.handle();
    setup(&handle)?;
    WaylandSource::new(conn.clone(), event_queue).insert(handle.clone()).map_err(|e| e.error)?;
    handle.insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, app| {
        if app.widget.tick() {
            app.dirty = true;
        }
        TimeoutAction::ToDuration(Duration::from_secs(1))
    })?;
    handle.insert_source(Timer::from_duration(Duration::from_millis(16)), |_, _, app| {
        if app.widget.animating() {
            app.dirty = true;
        }
        while let Ok((x, y, uris)) = app.drops.1.try_recv() {
            let ctl = Ctl { shell: app.shell.as_ref(), exit: Default::default(), minimize: Default::default() };
            app.widget.dropped(x, y, uris, &app.model, &ctl);
            app.want_exit |= ctl.exit.get();
            app.dirty = true;
        }
        TimeoutAction::ToDuration(Duration::from_millis(16))
    })?;

    while !app.exit {
        event_loop.dispatch(Duration::from_millis(250), &mut app)?;
        if app.want_exit {
            app.want_exit = false;
            app.request_exit();
        }
        if app.leaving && !app.widget.animating() {
            break;
        }
        if app.dirty {
            app.dirty = false;
            app.relayout_or_draw(&qh);
        }
        let _ = conn.flush();
    }
    Ok(())
}

/// The wl_output called `name` (wl_output v4 name event), bound on a queue of its own: the
/// lookup runs before the App exists.
fn output_named(conn: &Connection, globals: &GlobalList, name: &str) -> Option<wl_output::WlOutput> {
    struct Names(Vec<(wl_output::WlOutput, String)>);
    impl Dispatch<wl_output::WlOutput, ()> for Names {
        fn event(state: &mut Self, proxy: &wl_output::WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let wl_output::Event::Name { name } = event {
                state.0.push((proxy.clone(), name));
            }
        }
    }
    impl Dispatch<wayland_client::protocol::wl_registry::WlRegistry, wayland_client::globals::GlobalListContents> for Names {
        fn event(_: &mut Self, _: &wayland_client::protocol::wl_registry::WlRegistry, _: wayland_client::protocol::wl_registry::Event, _: &wayland_client::globals::GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    let mut queue = conn.new_event_queue::<Names>();
    let qh = queue.handle();
    let registry = globals.registry();
    for g in globals.contents().clone_list() {
        if g.interface == "wl_output" && g.version >= 4 {
            registry.bind::<wl_output::WlOutput, (), Names>(g.name, 4, &qh, ());
        }
    }
    let mut names = Names(Vec::new());
    queue.roundtrip(&mut names).ok()?;
    let found = names.0.into_iter().find(|(_, n)| n == name).map(|(o, _)| o);
    if found.is_none() {
        eprintln!("LUMEN_OUTPUT={name}: no such output, using the default");
    }
    found
}

fn bind<I, W>(globals: &GlobalList, qh: &QueueHandle<App<W>>) -> Option<I>
where
    I: Proxy + 'static,
    W: Widget,
    App<W>: Dispatch<I, ()>,
{
    globals.bind::<I, App<W>, ()>(qh, 1..=I::interface().version, ()).ok()
}

impl<W: Widget> App<W> {
    /// After the model changed: ask for a new size if needed, otherwise just redraw.
    fn relayout_or_draw(&mut self, qh: &QueueHandle<Self>) {
        let want = self.widget.size(&self.model);
        if want != self.asked {
            self.asked = want;
            self.layer.set_size(want.0, want.1);
            self.layer.commit();
            return; // draw on configure
        }
        self.draw(qh);
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured {
            return;
        }
        if self.frame_pending.is_some_and(|t| t.elapsed() < Duration::from_millis(100)) {
            self.dirty = true;
            return;
        }
        // The widget's size may change between frames (a menu switching titles).
        let want = self.widget.size(&self.model);
        if want != self.asked {
            self.asked = want;
            self.layer.set_size(want.0, want.1);
            self.layer.commit();
            return; // drawn on configure
        }
        let (w, h) = self.size;
        if w == 0 || h == 0 {
            return;
        }
        let s = self.scale.max(1) as u32;
        let t0 = std::time::Instant::now();
        let mut canvas = Canvas::new(w, h, s);
        self.widget.draw(&mut canvas, &self.model, w, h);
        let t1 = t0.elapsed();
        let (bw, bh) = ((w * s) as i32, (h * s) as i32);
        let stride = bw * 4;
        let (buffer, bytes) = match self.pool.create_buffer(bw, bh, stride, wl_shm::Format::Argb8888) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("buffer: {e}");
                return;
            }
        };
        canvas.write_argb(bytes);
        if std::env::var_os("LUMEN_DRAW_EACH").is_some() {
            eprintln!("draw {} {:.2} ms (widget {:.2} ms, {}x{} @{s})", self.widget.spec().namespace, t0.elapsed().as_secs_f64() * 1e3, t1.as_secs_f64() * 1e3, w, h);
        }
        if std::env::var_os("LUMEN_DRAW_PROFILE").is_some() {
            // Per second: frames drawn and the median draw time.
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let p = self.prof.get_or_insert_with(|| (std::time::Instant::now(), Vec::new()));
            p.1.push(ms);
            if p.0.elapsed().as_secs_f64() >= 1.0 {
                let mut v = std::mem::take(&mut p.1);
                v.sort_by(|a, b| a.total_cmp(b));
                eprintln!("draw {}: {} fps, draw median {:.2} ms, max {:.2} ms ({}x{} @{s})", self.widget.spec().namespace, v.len(), v[v.len() / 2], v[v.len() - 1], w, h);
                p.0 = std::time::Instant::now();
            }
        }
        let _ = t1;
        let surface = self.layer.wl_surface();
        if let Some(glass) = &self.glass {
            glass.clear();
            for (r, live) in self.widget.glass_live(&self.model, w, h) {
                glass.add_region(r.x, r.y, r.w, r.h, r.radius, r.material);
                if r.alpha < 1.0 && glass.version() >= 3 {
                    glass.set_region_alpha((r.alpha.clamp(0.0, 1.0) * 1000.0).round() as u32);
                }
                if let (Some([hv, pr, lx, ly]), true) = (live.interact, glass.version() >= 7) {
                    if hv > 0.001 || pr > 0.001 || live.shimmer > 0.0 {
                        glass.set_region_state((hv.clamp(0.0, 1.0) * 1000.0) as u32, (pr.clamp(0.0, 1.0) * 1000.0) as u32, lx as f64, ly as f64);
                    }
                }
                if glass.version() >= 8 {
                    if live.group != 0 {
                        glass.set_region_group(live.group);
                    }
                    if live.shimmer > 0.0 && live.shimmer < 1.0 {
                        glass.set_region_shimmer((live.shimmer * 1000.0) as u32);
                    }
                }
            }
        }
        if let Some(shell) = self.shell.as_ref().filter(|s| s.version() >= 2) {
            let rects = self.widget.icon_rects(&self.model);
            if rects != self.icon_rects {
                for r in &self.icon_rects {
                    if !rects.iter().any(|n| n.0 == r.0) {
                        shell.set_icon_rect(surface, r.0, 0, 0, 0, 0);
                    }
                }
                for r in &rects {
                    if !self.icon_rects.contains(r) {
                        shell.set_icon_rect(surface, r.0, r.1, r.2, r.3, r.4);
                    }
                }
                self.icon_rects = rects;
            }
        }
        if let Some(rects) = self.widget.input(&self.model, w, h).filter(|_| !self.leaving) {
            if let Ok(region) = smithay_client_toolkit::compositor::Region::new(&self.compositor) {
                for (x, y, rw, rh) in rects {
                    region.add(x, y, rw, rh);
                }
                surface.set_input_region(Some(region.wl_region()));
            }
        }
        surface.set_buffer_scale(s as i32);
        // A buffer of another size, or the first one: all of it.
        let full = self.last_buffer != (bw, bh);
        self.last_buffer = (bw, bh);
        match self.widget.damage().filter(|_| !full) {
            Some(rects) => {
                for (x, y, w, h) in rects {
                    let (x0, y0) = ((x * s as f32).floor() as i32, (y * s as f32).floor() as i32);
                    let (x1, y1) = (((x + w) * s as f32).ceil() as i32, ((y + h) * s as f32).ceil() as i32);
                    surface.damage_buffer(x0, y0, x1 - x0, y1 - y0);
                }
            }
            None => surface.damage_buffer(0, 0, bw, bh),
        }
        if buffer.attach_to(surface).is_err() {
            return;
        }
        surface.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
        self.frame_pending = Some(std::time::Instant::now());
        self.layer.commit();
    }
}

impl<W: Widget> CompositorHandler for App<W> {
    fn scale_factor_changed(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_surface::WlSurface, new_factor: i32) {
        if new_factor != self.scale {
            self.scale = new_factor;
            self.draw(qh);
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = None;
        // While animating, the next frame is drawn as soon as the compositor shows this one:
        // the display's rate (240 on the panel), not the 16 ms fallback timer's.
        if self.dirty || self.widget.animating() {
            self.dirty = false;
            self.relayout_or_draw(qh);
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl<W: Widget> OutputHandler for App<W> {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl<W: Widget> LayerShellHandler for App<W> {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        debug("layer surface closed");
        self.want_exit = true;
    }

    fn configure(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &LayerSurface, configure: LayerSurfaceConfigure, _: u32) {
        let (w, h) = configure.new_size;
        self.size = (if w == 0 { self.asked.0.max(1) } else { w }, if h == 0 { self.asked.1.max(1) } else { h });
        if !self.configured {
            crate::single::debug("configured; first draw");
        }
        self.configured = true;
        self.draw(qh);
    }
}

impl<W: Widget> WindowHandler for App<W> {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.want_exit = true;
    }

    fn configure(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &Window, _configure: WindowConfigure, _: u32) {
        // A fixed size: what the widget asks for.
        self.size = (self.asked.0.max(1), self.asked.1.max(1));
        self.configured = true;
        self.draw(qh);
    }
}

impl<W: Widget> SeatHandler for App<W> {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        self.seat.get_or_insert_with(|| seat.clone());
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
            if self.data_device.is_none() {
                self.data_device = self.data_manager.as_ref().map(|m| m.get_data_device(qh, &seat));
            }
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() && self.wants_keyboard {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl<W: Widget> PointerHandler for App<W> {
    fn pointer_frame(&mut self, _: &Connection, _qh: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            if &event.surface != self.layer.wl_surface() {
                continue;
            }
            let (x, y) = event.position;
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    let mut redraw = self.widget.hover(Some((x, y)), &self.model);
                    if self.pressed {
                        redraw |= self.widget.drag(x, y, &self.model);
                    }
                    if redraw {
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button: 0x110, serial, .. } => {
                    if let (Surf::Window(w), Some(seat)) = (&self.layer, &self.seat) {
                        if self.widget.grab(x, y) {
                            w.move_(seat, serial);
                            continue;
                        }
                    }
                    self.pressed = true;
                    if self.widget.press(x, y, &self.model) {
                        self.dirty = true;
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let dy = if vertical.absolute != 0.0 { vertical.absolute } else { vertical.discrete as f64 * 40.0 };
                    if dy != 0.0 && self.widget.scroll(dy, &self.model) {
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.widget.hover(None, &self.model) {
                        self.dirty = true;
                    }
                }
                PointerEventKind::Release { button: 0x111, .. } => {
                    let ctl = Ctl { shell: self.shell.as_ref(), exit: Default::default(), minimize: Default::default() };
                    self.widget.right_click(x, y, &self.model, &ctl);
                    self.want_exit |= ctl.exit.get();
        if ctl.minimize.get() {
            if let Surf::Window(w) = &self.layer {
                w.set_minimized();
            }
        }
                    if ctl.minimize.get() {
                        if let Surf::Window(w) = &self.layer {
                            w.set_minimized();
                        }
                    }
                    self.dirty = true;
                }
                PointerEventKind::Release { button: 0x110, .. } => {
                    self.pressed = false;
                    let ctl = Ctl { shell: self.shell.as_ref(), exit: Default::default(), minimize: Default::default() };
                    self.widget.click(x, y, &self.model, &ctl);
                    if ctl.exit.get() {
                        debug("closing after a click");
                    }
                    self.want_exit |= ctl.exit.get();
        if ctl.minimize.get() {
            if let Surf::Window(w) = &self.layer {
                w.set_minimized();
            }
        }
                    if ctl.minimize.get() {
                        if let Surf::Window(w) = &self.layer {
                            w.set_minimized();
                        }
                    }
                    self.dirty = true;
                }
                _ => {}
            }
        }
    }
}

impl<W: Widget> App<W> {
    /// Leave now, or after the widget's exit animation. While it plays the surface takes no
    /// keyboard or pointer, so the compositor can move on at once.
    fn request_exit(&mut self) {
        if self.leaving {
            return;
        }
        if !self.widget.leave() {
            self.exit = true;
            return;
        }
        self.leaving = true;
        self.layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        if let Ok(region) = smithay_client_toolkit::compositor::Region::new(&self.compositor) {
            self.layer.wl_surface().set_input_region(Some(region.wl_region()));
        }
        self.layer.wl_surface().commit();
        self.dirty = true;
    }

    fn on_key(&mut self, qh: &QueueHandle<Self>, event: KeyEvent) {
        let ctl = Ctl { shell: self.shell.as_ref(), exit: Default::default(), minimize: Default::default() };
        let redraw = self.widget.key(&event, &self.mods, &self.model, &ctl);
        self.want_exit |= ctl.exit.get();
        if ctl.minimize.get() {
            if let Surf::Window(w) = &self.layer {
                w.set_minimized();
            }
        }
        if redraw && !self.want_exit {
            self.relayout_or_draw(qh);
        }
    }
}

impl<W: Widget> KeyboardHandler for App<W> {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        let ctl = Ctl { shell: self.shell.as_ref(), exit: Default::default(), minimize: Default::default() };
        debug("keyboard left");
        self.widget.keyboard_left(&ctl);
        self.want_exit |= ctl.exit.get();
        if ctl.minimize.get() {
            if let Surf::Window(w) = &self.layer {
                w.set_minimized();
            }
        }
    }
    fn press_key(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.on_key(qh, event);
    }
    fn repeat_key(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.on_key(qh, event);
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: RawModifiers, _: u32) {
        self.mods = modifiers;
    }
}

impl<W: Widget> ShmHandler for App<W> {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_registry!(@<W: Widget> App<W>);

impl<W: Widget> ProvidesRegistryState for App<W> {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_dispatch2!(@<W: Widget> App<W>);

impl<W: Widget> Dispatch<LumenGlassManagerV1, ()> for App<W> {
    fn event(_: &mut Self, _: &LumenGlassManagerV1, _: <LumenGlassManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl<W: Widget> Dispatch<LumenGlassV1, ()> for App<W> {
    fn event(app: &mut Self, _: &LumenGlassV1, event: <LumenGlassV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let lumen_protocols::client::lumen_glass_v1::Event::Backdrop { luma } = event {
            app.model.backdrop = Some(luma.min(255) as u8);
            app.dirty = true;
        }
    }
}

impl<W: Widget> Dispatch<LumenShellV1, ()> for App<W> {
    fn event(app: &mut Self, _: &LumenShellV1, event: lumen_shell_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let m = &mut app.model;
        match event {
            lumen_shell_v1::Event::ToplevelAdded { id, app_id, title } => m.toplevels.push(Toplevel { id, app_id, title }),
            lumen_shell_v1::Event::ToplevelChanged { id, app_id, title } => {
                if let Some(t) = m.toplevels.iter_mut().find(|t| t.id == id) {
                    t.app_id = app_id;
                    t.title = title;
                }
            }
            lumen_shell_v1::Event::ToplevelRemoved { id } => m.toplevels.retain(|t| t.id != id),
            lumen_shell_v1::Event::Active { id } => m.active = id,
            _ => {}
        }
        app.dirty = true;
    }
}

/// Files dragged in: offered as text/uri-list, taken as a copy.
impl<W: Widget> DataDeviceHandler for App<W> {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice, x: f64, y: f64, surface: &wl_surface::WlSurface) {
        if surface != self.layer.wl_surface() {
            return;
        }
        let Some(offer) = self.data_device.as_ref().and_then(|d| d.data().drag_offer()) else {
            return;
        };
        let files = offer.with_mime_types(|m| m.iter().any(|t| t == "text/uri-list"));
        offer.accept_mime_type(offer.serial, files.then(|| "text/uri-list".to_string()));
        offer.set_actions(DndAction::Copy, DndAction::Copy);
        if files {
            self.drag_at = Some((x, y));
            if self.widget.drag_over(Some((x, y)), &self.model) {
                self.dirty = true;
            }
        }
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice) {
        if self.drag_at.take().is_some() && self.widget.drag_over(None, &self.model) {
            self.dirty = true;
        }
    }
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice, x: f64, y: f64) {
        if self.drag_at.is_some() {
            self.drag_at = Some((x, y));
            if self.widget.drag_over(Some((x, y)), &self.model) {
                self.dirty = true;
            }
        }
    }
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice) {
        let Some((x, y)) = self.drag_at.take() else { return };
        let _ = self.widget.drag_over(None, &self.model);
        self.dirty = true;
        let Some(offer) = self.data_device.as_ref().and_then(|d| d.data().drag_offer()) else {
            return;
        };
        let Ok(pipe) = offer.receive("text/uri-list".to_string()) else { return };
        let _ = self.conn.flush();
        let (tx, conn) = (self.drops.0.clone(), self.conn.clone());
        // The source writes once it sees our request: read off the loop.
        std::thread::spawn(move || {
            use std::io::Read;
            let mut text = String::new();
            let mut f = std::fs::File::from(std::os::fd::OwnedFd::from(pipe));
            let _ = f.read_to_string(&mut text);
            offer.finish();
            offer.destroy();
            let _ = conn.flush();
            let uris: Vec<String> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect();
            if !uris.is_empty() {
                let _ = tx.send((x, y, uris));
            }
        });
    }
}

impl<W: Widget> DataOfferHandler for App<W> {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, offer: &mut DragOffer, _: DndAction) {
        offer.set_actions(DndAction::Copy, DndAction::Copy);
    }
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}
