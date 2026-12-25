use std::collections::VecDeque;
use std::ffi::c_void;
use std::num::NonZeroU32;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Instant;

use calloop::ping::{make_ping, Ping};
use calloop::{EventLoop, LoopSignal};
use calloop_wayland_source::WaylandSource;
use egui_glow::glow;
use glutin::config::{Config, ConfigTemplateBuilder};
use glutin::context::{ContextApi, ContextAttributesBuilder, PossiblyCurrentContext, Version};
use glutin::display::{Display, DisplayApiPreference};
use glutin::prelude::*;
use glutin::surface::{Surface, SurfaceAttributesBuilder, WindowSurface};
use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};
use sctk::compositor::{CompositorHandler, CompositorState, FrameCallbackData};
use sctk::delegate_registry;
use sctk::dispatch2::Dispatch2;
use sctk::output::{OutputHandler, OutputState};
use sctk::reexports::client as wayland_client;
use sctk::reexports::protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3, zwp_text_input_v3,
    zwp_text_input_v3::ZwpTextInputV3,
};
use sctk::registry::{ProvidesRegistryState, RegistryState};
use sctk::registry_handlers;
use sctk::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers};
use sctk::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use sctk::seat::{Capability, SeatHandler, SeatState};
use sctk::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use sctk::shell::WaylandSurface;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};

const DEFAULT_WIDTH: u32 = 720;
const DEFAULT_HEIGHT: u32 = 520;

#[derive(Default)]
pub struct Control {
    pub close: bool,
    pub exit_code: Option<i32>,
    pub cursor_rect: Option<egui::Rect>,
}

pub trait Ui {
    fn update(&mut self, ctx: &egui::Context, ctl: &mut Control);
    fn exit_code_on_close(&self) -> i32;
}

pub fn run(app: impl Ui + 'static) -> Result<i32, String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("wayland connect: {e}"))?;
    let (globals, queue) = registry_queue_init(&conn).map_err(|e| format!("registry init: {e}"))?;
    let qh = queue.handle();

    let compositor =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("compositor: {e}"))?;
    let layer_shell = LayerShell::bind(&globals, &qh).map_err(|e| format!("layer shell: {e}"))?;
    let surface = compositor.create_surface(&qh);
    let layer =
        layer_shell.create_layer_surface(&qh, surface.clone(), Layer::Overlay, Some("jarul"), None);
    layer.set_anchor(Anchor::empty());
    layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    layer.set_size(DEFAULT_WIDTH, DEFAULT_HEIGHT);
    layer.commit();

    let text_input_manager: Option<ZwpTextInputManagerV3> =
        globals.bind(&qh, 1..=1, TextInputData).ok();

    let egui_ctx = egui::Context::default();
    egui_ctx.set_fonts(egui::FontDefinitions::default());

    let mut event_loop: EventLoop<State> =
        EventLoop::try_new().map_err(|e| format!("event loop: {e}"))?;
    let loop_signal = event_loop.get_signal();
    let (ping, ping_source) = make_ping().map_err(|e| format!("ping: {e}"))?;

    let mut state = State {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        conn,
        qh,
        layer,
        surface,
        text_input_manager,
        text_input: None,
        text_input_committed: false,
        keyboard: None,
        keyboard_focus: false,
        pointer: None,
        logical_size: (DEFAULT_WIDTH, DEFAULT_HEIGHT),
        scale: 1.0,
        configured: false,
        display: None,
        config: None,
        egl_surface: None,
        context: None,
        painter: None,
        egui_ctx,
        events: VecDeque::new(),
        modifiers: Modifiers::default(),
        dirty: false,
        exit_code: 0,
        start: Instant::now(),
        loop_signal,
        ping,
        app: Box::new(app),
    };

    let wayland_source = WaylandSource::new(state.conn.clone(), queue);
    event_loop
        .handle()
        .insert_source(wayland_source, |_, queue, state| {
            let result = queue.dispatch_pending(state);
            if state.dirty {
                state.draw();
            }
            result
        })
        .map_err(|e| format!("insert wayland source: {e}"))?;

    event_loop
        .handle()
        .insert_source(ping_source, |_, _, state| {
            state.dirty = true;
            state.draw();
        })
        .map_err(|e| format!("insert ping source: {e}"))?;

    let repaint_ping = state.ping.clone();
    state.egui_ctx.set_request_repaint_callback(move |_info| {
        repaint_ping.ping();
    });

    event_loop
        .run(None, &mut state, |_| {})
        .map_err(|e| format!("event loop: {e}"))?;
    Ok(state.exit_code)
}

struct State {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    conn: Connection,
    qh: QueueHandle<State>,
    layer: LayerSurface,
    surface: wl_surface::WlSurface,
    text_input_manager: Option<ZwpTextInputManagerV3>,
    text_input: Option<ZwpTextInputV3>,
    text_input_committed: bool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keyboard_focus: bool,
    pointer: Option<wl_pointer::WlPointer>,
    logical_size: (u32, u32),
    scale: f64,
    configured: bool,
    display: Option<Display>,
    config: Option<Config>,
    egl_surface: Option<Surface<WindowSurface>>,
    context: Option<PossiblyCurrentContext>,
    painter: Option<egui_glow::Painter>,
    egui_ctx: egui::Context,
    events: VecDeque<egui::Event>,
    modifiers: Modifiers,
    dirty: bool,
    exit_code: i32,
    start: Instant,
    loop_signal: LoopSignal,
    ping: Ping,
    app: Box<dyn Ui>,
}

fn raw_display_handle(conn: &Connection) -> RawDisplayHandle {
    let ptr = conn.display().id().as_ptr();
    RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(ptr as *mut c_void).expect("wl_display ptr"),
    ))
}

fn raw_window_handle(surface: &wl_surface::WlSurface) -> RawWindowHandle {
    let ptr = surface.id().as_ptr();
    RawWindowHandle::Wayland(WaylandWindowHandle::new(
        NonNull::new(ptr as *mut c_void).expect("wl_surface ptr"),
    ))
}

impl State {
    fn pixel_size(&self) -> (NonZeroU32, NonZeroU32) {
        let (w, h) = self.logical_size;
        (
            NonZeroU32::new(((w as f64 * self.scale) as u32).max(1)).unwrap(),
            NonZeroU32::new(((h as f64 * self.scale) as u32).max(1)).unwrap(),
        )
    }

    fn init_egl(&mut self) -> Result<(), String> {
        let raw_display = raw_display_handle(&self.conn);
        let display = unsafe { Display::new(raw_display, DisplayApiPreference::Egl) }
            .map_err(|e| format!("EGL display: {e}"))?;

        let template = ConfigTemplateBuilder::new()
            .with_alpha_size(8)
            .with_transparency(true)
            .build();
        let config = unsafe { display.find_configs(template) }
            .map_err(|e| format!("EGL configs: {e}"))?
            .next()
            .ok_or_else(|| "no EGL config".to_owned())?;

        let raw_window = raw_window_handle(&self.surface);
        let (pw, ph) = self.pixel_size();
        let attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(raw_window, pw, ph);
        let egl_surface = unsafe { display.create_window_surface(&config, &attrs) }
            .map_err(|e| format!("EGL surface: {e}"))?;

        let ctx_attrs = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(Version::new(3, 0))))
            .build(Some(raw_window));
        let not_current = unsafe { display.create_context(&config, &ctx_attrs) }
            .map_err(|e| format!("EGL context: {e}"))?;
        let context = not_current
            .make_current(&egl_surface)
            .map_err(|e| format!("EGL make current: {e}"))?;

        let glow_context = unsafe {
            glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name))
        };
        let painter = egui_glow::Painter::new(Arc::new(glow_context), "", None, false)
            .map_err(|e| format!("egui painter: {e}"))?;

        self.display = Some(display);
        self.config = Some(config);
        self.egl_surface = Some(egl_surface);
        self.context = Some(context);
        self.painter = Some(painter);
        Ok(())
    }

    fn resize_egl(&mut self) {
        let (Some(egl_surface), Some(context)) = (&self.egl_surface, &self.context) else {
            return;
        };
        let (pw, ph) = self.pixel_size();
        egl_surface.resize(context, pw, ph);
    }

    fn draw(&mut self) {
        self.dirty = false;

        let (pw, ph) = self.pixel_size();
        let size_px = [pw.get(), ph.get()];

        let (Some(painter), Some(context)) = (&mut self.painter, &self.context) else {
            return;
        };

        let (w, h) = self.logical_size;
        let ppp = self.scale as f32;
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w as f32, h as f32));
        let viewport = egui::ViewportInfo {
            native_pixels_per_point: Some(ppp),
            ..Default::default()
        };
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(egui::ViewportId::ROOT, viewport);
        let raw_input = egui::RawInput {
            viewport_id: egui::ViewportId::ROOT,
            viewports,
            screen_rect: Some(screen),
            max_texture_side: Some(2048),
            time: Some(self.start.elapsed().as_secs_f64()),
            events: self.events.drain(..).collect(),
            ..Default::default()
        };

        let mut ctl = Control::default();
        self.egui_ctx.begin_pass(raw_input);
        self.app.update(&self.egui_ctx, &mut ctl);
        let output = self.egui_ctx.end_pass();

        if let Some(rect) = ctl.cursor_rect {
            if let Some(text_input) = &self.text_input {
                text_input.set_cursor_rectangle(
                    rect.min.x.round() as i32,
                    rect.min.y.round() as i32,
                    (rect.width() * ppp).round() as i32,
                    (rect.height() * ppp).round() as i32,
                );
                text_input.commit();
            }
        }

        if ctl.close {
            self.exit_code = ctl
                .exit_code
                .unwrap_or_else(|| self.app.exit_code_on_close());
            self.loop_signal.stop();
        }

        let primitives = self.egui_ctx.tessellate(output.shapes, ppp);
        painter.clear(size_px, [0.0, 0.0, 0.0, 0.0]);
        painter.paint_and_update_textures(size_px, ppp, &primitives, &output.textures_delta);

        let _ = self.egl_surface.as_ref().map(|s| s.swap_buffers(context));

        self.surface
            .damage_buffer(0, 0, pw.get() as i32, ph.get() as i32);
        self.surface
            .frame(&self.qh, FrameCallbackData(self.surface.clone()));
        self.layer.commit();
    }

    fn close_with_default(&mut self) {
        self.exit_code = self.app.exit_code_on_close();
        self.loop_signal.stop();
    }

    fn egui_modifiers(&self) -> egui::Modifiers {
        egui::Modifiers {
            alt: self.modifiers.alt,
            ctrl: self.modifiers.ctrl,
            shift: self.modifiers.shift,
            mac_cmd: false,
            command: self.modifiers.logo,
        }
    }

    fn push_key(&mut self, event: KeyEvent, pressed: bool, repeat: bool) {
        let modifiers = self.egui_modifiers();
        if let Some(key) = map_keysym(event.keysym) {
            self.events.push_back(egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat,
                modifiers,
            });
        }
        if pressed {
            if let Some(text) = event.utf8 {
                if !self.text_input_committed {
                    self.events.push_back(egui::Event::Text(text));
                }
            }
        }
        self.dirty = true;
    }

    fn push_pointer_button(&mut self, pos: (f64, f64), button: u32, pressed: bool) {
        let button = match button {
            0x110 => egui::PointerButton::Primary,
            0x111 => egui::PointerButton::Secondary,
            0x112 => egui::PointerButton::Middle,
            _ => return,
        };
        self.events.push_back(egui::Event::PointerButton {
            pos: egui::pos2(pos.0 as f32, pos.1 as f32),
            button,
            pressed,
            modifiers: self.egui_modifiers(),
        });
        self.dirty = true;
    }
}

fn map_keysym(keysym: Keysym) -> Option<egui::Key> {
    Some(match keysym {
        Keysym::Escape => egui::Key::Escape,
        Keysym::Return | Keysym::KP_Enter => egui::Key::Enter,
        Keysym::BackSpace => egui::Key::Backspace,
        Keysym::Tab | Keysym::ISO_Left_Tab => egui::Key::Tab,
        Keysym::Delete => egui::Key::Delete,
        Keysym::Home => egui::Key::Home,
        Keysym::End => egui::Key::End,
        Keysym::Left => egui::Key::ArrowLeft,
        Keysym::Right => egui::Key::ArrowRight,
        Keysym::Up => egui::Key::ArrowUp,
        Keysym::Down => egui::Key::ArrowDown,
        Keysym::space => egui::Key::Space,
        Keysym::Prior => egui::Key::PageUp,
        Keysym::Next => egui::Key::PageDown,
        Keysym::Insert => egui::Key::Insert,
        Keysym::F1 => egui::Key::F1,
        Keysym::F2 => egui::Key::F2,
        Keysym::F3 => egui::Key::F3,
        Keysym::F4 => egui::Key::F4,
        Keysym::F5 => egui::Key::F5,
        Keysym::F6 => egui::Key::F6,
        Keysym::F7 => egui::Key::F7,
        Keysym::F8 => egui::Key::F8,
        Keysym::F9 => egui::Key::F9,
        Keysym::F10 => egui::Key::F10,
        Keysym::F11 => egui::Key::F11,
        Keysym::F12 => egui::Key::F12,
        _ => return None,
    })
}

struct TextInputData;

impl Dispatch2<ZwpTextInputV3, State> for TextInputData {
    fn event(
        &self,
        state: &mut State,
        _proxy: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _conn: &Connection,
        _qh: &QueueHandle<State>,
    ) {
        if let zwp_text_input_v3::Event::CommitString { text: Some(text) } = event {
            state.text_input_committed = true;
            state.events.push_back(egui::Event::Text(text));
            state.dirty = true;
        }
    }
}

impl Dispatch2<ZwpTextInputManagerV3, State> for TextInputData {
    fn event(
        &self,
        _state: &mut State,
        _proxy: &ZwpTextInputManagerV3,
        _event: <ZwpTextInputManagerV3 as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<State>,
    ) {
    }
}

impl CompositorHandler for State {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        let factor = new_factor as f64;
        if (self.scale - factor).abs() > f64::EPSILON {
            self.scale = factor;
            self.resize_egl();
            self.dirty = true;
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        if self.dirty {
            self.draw();
        }
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }
}

impl LayerShellHandler for State {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _layer: &LayerSurface) {
        self.close_with_default();
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if let Some(w) = NonZeroU32::new(configure.new_size.0) {
            if let Some(h) = NonZeroU32::new(configure.new_size.1) {
                self.logical_size = (w.get(), h.get());
            }
        }

        if !self.configured {
            self.configured = true;
            if let Err(err) = self.init_egl() {
                eprintln!("jarul: {err}");
                self.exit_code = 1;
                self.loop_signal.stop();
                return;
            }
            self.dirty = true;
            self.draw();
        } else {
            self.resize_egl();
            self.dirty = true;
        }
    }
}

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
        if self.text_input.is_none() {
            if let Some(manager) = &self.text_input_manager {
                self.text_input = Some(manager.get_text_input(&seat, qh, TextInputData));
            }
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_some() {
            if let Some(keyboard) = self.keyboard.take() {
                keyboard.release();
            }
        }
        if capability == Capability::Pointer && self.pointer.is_some() {
            if let Some(pointer) = self.pointer.take() {
                pointer.release();
            }
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {
    }
}

impl KeyboardHandler for State {
    fn enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
        if self.layer.wl_surface() == surface {
            self.keyboard_focus = true;
            self.text_input_committed = false;
            if let Some(text_input) = &self.text_input {
                text_input.enable();
                text_input.commit();
            }
        }
    }

    fn leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
        if self.layer.wl_surface() == surface {
            self.keyboard_focus = false;
            if let Some(text_input) = &self.text_input {
                text_input.disable();
                text_input.commit();
            }
            self.close_with_default();
        }
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        self.push_key(event, true, false);
    }

    fn release_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        self.push_key(event, false, false);
    }

    fn repeat_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        self.push_key(event, true, true);
    }

    fn update_modifiers(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        modifiers: Modifiers,
        _raw_modifiers: sctk::seat::keyboard::RawModifiers,
        _layout: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for State {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if event.surface != *self.layer.wl_surface() {
                continue;
            }
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.events.push_back(egui::Event::PointerMoved(egui::pos2(
                        event.position.0 as f32,
                        event.position.1 as f32,
                    )));
                    self.dirty = true;
                }
                PointerEventKind::Leave { .. } => {
                    self.events.push_back(egui::Event::PointerGone);
                    self.dirty = true;
                }
                PointerEventKind::Press { button, .. } => {
                    self.push_pointer_button(event.position, button, true);
                }
                PointerEventKind::Release { button, .. } => {
                    self.push_pointer_button(event.position, button, false);
                }
                PointerEventKind::Axis { .. } => {}
            }
        }
    }
}

delegate_registry!(State);

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![SeatState, OutputState];
}

sctk::delegate_dispatch2!(State);
