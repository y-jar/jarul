//! Wayland layer-shell overlay: window, wl_shm buffers, egui frame loop, input.
//!
//! This is the only file that talks to Wayland. UI code implements [`Ui`] and
//! never sees a Wayland type. Frames are rendered by the software rasterizer
//! into shared-memory buffers and committed to the compositor.

use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::blur::CompositorBlur;
use crate::pixelate::{self, Pixelate};
use crate::raster::{self, Target};
use crate::textures::TextureStore;
use calloop::ping::{make_ping, Ping};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle, LoopSignal};
use calloop_wayland_source::WaylandSource;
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
use sctk::shm::slot::{Buffer, SlotPool};
use sctk::shm::{Shm, ShmHandler};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};

/// Initial surface size in logical pixels.
const DEFAULT_WIDTH: u32 = 720;
const DEFAULT_HEIGHT: u32 = 520;
/// How long a keyboard-focus loss may last before the launcher closes.
///
/// Some compositors (mango included) briefly move keyboard focus away from a
/// layer surface and straight back on every mouse click. Closing at once on
/// "focus lost" made every click close the launcher before the click was even
/// delivered. A real click-away never gets focus back, so it still closes.
const FOCUS_LOSS_GRACE: Duration = Duration::from_millis(120);
/// Cap repaint rate to ~60 Hz; scrolling at 144 Hz burns CPU for little gain.
const MIN_FRAME_INTERVAL: Duration = Duration::from_micros(16_667);

/// Linux evdev button codes as reported by `wl_pointer`.
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// Per-frame requests from the UI back to the window.
#[derive(Default)]
pub struct Control {
    /// Set by [`Control::close`] / [`Control::close_with`].
    pub should_close: bool,
    /// Exit code to use when closing; `None` means [`Ui::exit_code_on_close`].
    pub exit_code: Option<i32>,
    /// Where the text cursor is, so an input method can place its popup.
    pub cursor_rect: Option<egui::Rect>,
}

impl Control {
    /// Closes the window using the UI's default exit code.
    pub fn close(&mut self) {
        self.should_close = true;
    }

    /// Closes the window with an explicit exit code.
    pub fn close_with(&mut self, code: i32) {
        self.should_close = true;
        self.exit_code = Some(code);
    }
}

/// A screen drawn inside the overlay window.
pub trait Ui {
    /// Draws one frame.
    fn update(&mut self, ctx: &egui::Context, ctl: &mut Control);
    /// Exit code used when the window closes without an explicit code (Esc).
    fn exit_code_on_close(&self) -> i32;
    /// Whether to ask the compositor (via protocols) to blur behind the window.
    fn wants_compositor_blur(&self) -> bool;
    /// Whether to play the pixelate-out animation when closing.
    fn wants_close_animation(&self) -> bool;
    /// Multiplier applied to mouse-wheel scrolling (touchpads are not scaled).
    fn scroll_speed(&self) -> f32;
}

/// Scroll distance egui should apply for one Wayland axis event.
///
/// `absolute` is in logical pixels; a single wheel notch reports only about
/// 10 to 15 of them, which feels like a crawl, so wheels are scaled by
/// `wheel_speed`. Touchpads (`is_wheel == false`) already report the exact
/// finger distance and are passed through. The sign is flipped because
/// Wayland's positive means "down" while egui's positive moves content down.
fn scroll_delta(absolute: f64, is_wheel: bool, wheel_speed: f32) -> f32 {
    let scale = if is_wheel { wheel_speed } else { 1.0 };
    -(absolute as f32) * scale
}

/// Converts an egui rectangle to the surface-local logical cursor rectangle
/// expected by `zwp_text_input_v3.set_cursor_rectangle`.
fn cursor_rectangle(rect: egui::Rect) -> (i32, i32, i32, i32) {
    (
        rect.min.x.round() as i32,
        rect.min.y.round() as i32,
        rect.width().round() as i32,
        rect.height().round() as i32,
    )
}

/// Opens the overlay, runs `app` until it closes and returns the exit code.
pub fn run(app: impl Ui + 'static) -> Result<i32, String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("wayland connect: {e}"))?;
    let (globals, queue) = registry_queue_init(&conn).map_err(|e| format!("registry init: {e}"))?;
    let qh = queue.handle();

    let compositor =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("compositor: {e}"))?;
    let layer_shell = LayerShell::bind(&globals, &qh).map_err(|e| format!("layer shell: {e}"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("wl_shm: {e}"))?;
    let surface = compositor.create_surface(&qh);
    let layer =
        layer_shell.create_layer_surface(&qh, surface.clone(), Layer::Overlay, Some("jarul"), None);
    layer.set_anchor(Anchor::empty());
    layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    layer.set_size(DEFAULT_WIDTH, DEFAULT_HEIGHT);

    // Blur must be requested before the first commit so it applies immediately.
    let compositor_blur = if app.wants_compositor_blur() {
        CompositorBlur::request(&globals, &qh, &compositor, &surface)
    } else {
        None
    };
    layer.commit();

    let text_input_manager: Option<ZwpTextInputManagerV3> =
        globals.bind(&qh, 1..=1, TextInputData).ok();

    let egui_ctx = egui::Context::default();
    egui_ctx.set_fonts(egui::FontDefinitions::default());

    let mut event_loop: EventLoop<'static, State> =
        EventLoop::try_new().map_err(|e| format!("event loop: {e}"))?;
    let loop_signal = event_loop.get_signal();
    let loop_handle = event_loop.handle();
    let (ping, ping_source) = make_ping().map_err(|e| format!("ping: {e}"))?;

    let mut state = State {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        conn,
        qh,
        layer,
        surface,
        compositor_blur,
        text_input_manager,
        text_input: None,
        text_input_committed: false,
        keyboard: None,
        keyboard_focus: false,
        pointer: None,
        logical_size: (DEFAULT_WIDTH, DEFAULT_HEIGHT),
        scale: 1.0,
        configured: false,
        shm,
        pool: None,
        buffers: Vec::new(),
        buffer_size: None,
        texture_store: TextureStore::new(),
        egui_ctx,
        events: VecDeque::new(),
        modifiers: Modifiers::default(),
        dirty: false,
        pacing: FramePacing::default(),
        last_present: None,
        throttle_pending: false,
        close_animation: None,
        exit_code: 0,
        start: Instant::now(),
        loop_signal,
        loop_handle,
        focus_loss_pending: false,
        scroll_is_wheel: true,
        ping,
        app: Box::new(app),
    };

    let wayland_source = WaylandSource::new(state.conn.clone(), queue);
    event_loop
        .handle()
        .insert_source(wayland_source, |_, queue, state| {
            let result = queue.dispatch_pending(state);
            if state.dirty {
                state.request_redraw();
            }
            result
        })
        .map_err(|e| format!("insert wayland source: {e}"))?;

    event_loop
        .handle()
        .insert_source(ping_source, |_, _, state| {
            state.request_redraw();
        })
        .map_err(|e| format!("insert ping source: {e}"))?;

    let repaint_ping = state.ping.clone();
    let repaint_generation = Arc::new(AtomicU64::new(0));
    state.egui_ctx.set_request_repaint_callback(move |info| {
        let generation = repaint_generation.fetch_add(1, Ordering::Relaxed) + 1;
        if info.delay.is_zero() {
            repaint_ping.ping();
        } else {
            let ping = repaint_ping.clone();
            let generation_check = repaint_generation.clone();
            std::thread::spawn(move || {
                std::thread::sleep(info.delay);
                if generation_check.load(Ordering::Relaxed) == generation {
                    ping.ping();
                }
            });
        }
    });

    event_loop
        .run(None, &mut state, |_| {})
        .map_err(|e| format!("event loop: {e}"))?;
    Ok(state.exit_code)
}

/// Tracks whether a compositor frame callback is outstanding, so we never
/// commit more than one frame per compositor refresh.
#[derive(Debug, Default, PartialEq, Eq)]
struct FramePacing {
    frame_pending: bool,
}

impl FramePacing {
    /// True when it is safe to commit now (no frame callback outstanding).
    fn may_commit(&self) -> bool {
        !self.frame_pending
    }

    /// Call immediately after committing a frame and registering a frame
    /// callback.
    fn committed(&mut self) {
        self.frame_pending = true;
    }

    /// Call at the top of the frame-callback handler, unconditionally.
    fn frame_done(&mut self) {
        self.frame_pending = false;
    }
}

/// Maximum time to wait for a free shm buffer during close animation. The
/// animation itself takes about 200 ms; a busy compositor must not be able to
/// leave a live, black overlay forever.
const CLOSE_ANIMATION_TIMEOUT: Duration = Duration::from_millis(500);

fn close_animation_expired(started: Instant, now: Instant) -> bool {
    now.saturating_duration_since(started) >= CLOSE_ANIMATION_TIMEOUT
}

/// In-flight CPU pixelate-out animation.
struct CloseAnimation {
    snapshot: Pixelate,
    next_level: usize,
    started: Instant,
}

/// All window state shared by the Wayland callbacks and the render loop.
struct State {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    conn: Connection,
    qh: QueueHandle<State>,
    layer: LayerSurface,
    surface: wl_surface::WlSurface,
    /// Blur registered through a protocol, if the compositor offers one.
    /// Never read: it is held so the protocol objects stay alive.
    #[allow(dead_code)]
    compositor_blur: Option<CompositorBlur>,
    text_input_manager: Option<ZwpTextInputManagerV3>,
    text_input: Option<ZwpTextInputV3>,
    text_input_committed: bool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keyboard_focus: bool,
    pointer: Option<wl_pointer::WlPointer>,
    logical_size: (u32, u32),
    scale: f64,
    configured: bool,
    shm: Shm,
    /// Growing shm pool shared by both buffers.
    pool: Option<SlotPool>,
    /// Two reusable buffers; each is active until the compositor releases it.
    buffers: Vec<Buffer>,
    /// Physical `(width, height)` of the current buffers.
    buffer_size: Option<(u32, u32)>,
    texture_store: TextureStore,
    egui_ctx: egui::Context,
    events: VecDeque<egui::Event>,
    modifiers: Modifiers,
    dirty: bool,
    pacing: FramePacing,
    last_present: Option<Instant>,
    throttle_pending: bool,
    close_animation: Option<CloseAnimation>,
    exit_code: i32,
    start: Instant,
    loop_signal: LoopSignal,
    loop_handle: LoopHandle<'static, State>,
    /// A keyboard-focus loss is waiting out [`FOCUS_LOSS_GRACE`].
    focus_loss_pending: bool,
    /// The last scroll event came from a wheel (not a touchpad/finger).
    scroll_is_wheel: bool,
    ping: Ping,
    app: Box<dyn Ui>,
}

/// Physical buffer dimensions and stride for a logical surface size.
fn buffer_layout(logical_size: (u32, u32), scale: f64) -> Result<(i32, i32, i32), String> {
    let to_pixels = |logical: u32| -> Result<i32, String> {
        let pixels = ((f64::from(logical) * scale) as u32).max(1);
        i32::try_from(pixels).map_err(|_| format!("surface dimension {pixels} exceeds i32"))
    };
    let width = to_pixels(logical_size.0)?;
    let height = to_pixels(logical_size.1)?;
    let stride = width
        .checked_mul(4)
        .ok_or_else(|| "buffer stride overflow".to_owned())?;
    Ok((width, height, stride))
}

impl State {
    /// Allocates or replaces the two shm buffers when the physical size
    /// changes. The pool only grows; old buffers are destroyed by sctk after
    /// the compositor releases them.
    fn ensure_buffers(&mut self) -> Result<(), String> {
        let (width, height, stride) = buffer_layout(self.logical_size, self.scale)?;
        let size = (width as u32, height as u32);
        if self.buffer_size == Some(size) && self.buffers.len() == 2 {
            return Ok(());
        }
        if !self.shm.formats().contains(&wl_shm::Format::Argb8888) {
            return Err("compositor does not advertise wl_shm ARGB8888".to_owned());
        }
        let len = (height as usize)
            .checked_mul(stride as usize)
            .ok_or_else(|| "buffer size overflow".to_owned())?;
        if self.pool.is_none() {
            // Two buffers fit without growing the pool in the common case.
            let capacity = len
                .checked_mul(2)
                .ok_or_else(|| "buffer pool size overflow".to_owned())?;
            let shm = &self.shm;
            self.pool = Some(SlotPool::new(capacity, shm).map_err(|e| format!("shm pool: {e}"))?);
        }
        let pool = self.pool.as_mut().expect("pool was just created");
        self.buffers.clear();
        for _ in 0..2 {
            let buffer = pool
                .create_buffer(width, height, stride, wl_shm::Format::Argb8888)
                .map(|(buffer, _canvas)| buffer)
                .map_err(|e| format!("shm buffer: {e}"))?;
            self.buffers.push(buffer);
        }
        self.buffer_size = Some(size);
        Ok(())
    }

    /// Index of a buffer the compositor is not currently reading.
    fn free_buffer_index(&self) -> Option<usize> {
        self.buffers
            .iter()
            .position(|buffer| !buffer.slot().has_active_buffers())
    }

    /// Request a redraw. Draws immediately only when no frame callback is
    /// outstanding (idle kickstart); otherwise leaves `dirty` set for the next
    /// frame callback, which is the vsync-paced commit point.
    fn request_redraw(&mut self) {
        self.dirty = true;
        if self.pacing.may_commit() {
            self.draw();
        }
    }

    /// Renders one frame into a free shm buffer and commits it.
    ///
    /// If both buffers are still held by the compositor, `dirty` stays set and
    /// the next buffer release or frame callback retries the draw.
    fn draw(&mut self) {
        if !self.configured || self.close_animation.is_some() {
            return;
        }
        if let Some(last) = self.last_present {
            let elapsed = last.elapsed();
            if elapsed < MIN_FRAME_INTERVAL {
                if !self.throttle_pending {
                    self.throttle_pending = true;
                    let timer = Timer::from_duration(MIN_FRAME_INTERVAL - elapsed);
                    let _ = self.loop_handle.insert_source(timer, |_, _, state| {
                        state.throttle_pending = false;
                        state.request_redraw();
                        TimeoutAction::Drop
                    });
                }
                return;
            }
        }
        if let Err(err) = self.ensure_buffers() {
            self.fail(&err);
            return;
        }
        let Some(buffer_index) = self.free_buffer_index() else {
            return;
        };
        let (width, height, stride) = match buffer_layout(self.logical_size, self.scale) {
            Ok(layout) => layout,
            Err(err) => {
                self.fail(&err);
                return;
            }
        };

        let mut ctl = Control::default();
        let (primitives, textures_delta) = self.render_egui(&mut ctl);
        if let Err(err) = self.texture_store.apply_set(&textures_delta) {
            eprintln!("jarul: {err}");
        }

        let close_snapshot = {
            let pool = self.pool.as_mut().expect("ensure_buffers created the pool");
            let canvas = self.buffers[buffer_index]
                .canvas(pool)
                .expect("selected buffer must be free");
            canvas.fill(0);
            let mut target = Target {
                pixels: canvas,
                width: width as usize,
                height: height as usize,
                stride: stride as usize,
            };
            raster::paint(
                &mut target,
                &primitives,
                self.texture_store.textures(),
                self.scale as f32,
            );
            if ctl.should_close && self.app.wants_close_animation() {
                Some(Pixelate::capture(&target))
            } else {
                None
            }
        };
        self.texture_store.apply_free(&textures_delta);

        if let Err(err) = self.buffers[buffer_index].attach_to(&self.surface) {
            self.fail(&format!("shm attach: {err}"));
            return;
        }
        self.surface.damage_buffer(0, 0, width, height);
        self.surface
            .frame(&self.qh, FrameCallbackData(self.surface.clone()));
        self.layer.commit();
        self.pacing.committed();
        self.last_present = Some(Instant::now());
        self.dirty = false;

        if ctl.should_close {
            self.exit_code = ctl
                .exit_code
                .unwrap_or_else(|| self.app.exit_code_on_close());
            if let Some(snapshot) = close_snapshot {
                self.start_close_animation(snapshot);
            } else {
                self.loop_signal.stop();
            }
        }
    }

    fn start_close_animation(&mut self, snapshot: Pixelate) {
        self.close_animation = Some(CloseAnimation {
            snapshot,
            next_level: 0,
            started: Instant::now(),
        });
        self.advance_close_animation();
    }

    fn schedule_close_animation_tick(&self, delay: Duration) {
        let timer = Timer::from_duration(delay);
        let _ = self.loop_handle.insert_source(timer, |_, _, state| {
            state.advance_close_animation();
            TimeoutAction::Drop
        });
    }

    /// Draws the next mosaic level into a free buffer; retries until the
    /// bounded close-animation deadline when both buffers are still held.
    fn advance_close_animation(&mut self) {
        let Some(next_level) = self.close_animation.as_ref().map(|a| a.next_level) else {
            return;
        };
        if next_level >= pixelate::LEVELS.len() {
            self.close_animation = None;
            self.loop_signal.stop();
            return;
        }
        if let Err(err) = self.ensure_buffers() {
            self.fail(&err);
            return;
        }
        let Some(buffer_index) = self.free_buffer_index() else {
            let expired = self.close_animation.as_ref().is_some_and(|animation| {
                close_animation_expired(animation.started, Instant::now())
            });
            if expired {
                self.close_animation = None;
                self.dirty = false;
                self.loop_signal.stop();
            } else {
                self.schedule_close_animation_tick(Duration::from_millis(1));
            }
            return;
        };
        let (width, height, stride) = match buffer_layout(self.logical_size, self.scale) {
            Ok(layout) => layout,
            Err(err) => {
                self.fail(&err);
                return;
            }
        };
        let level = pixelate::LEVELS[next_level];
        {
            let State {
                close_animation,
                pool,
                buffers,
                ..
            } = self;
            let snapshot = &close_animation
                .as_ref()
                .expect("animation checked above")
                .snapshot;
            let pool = pool.as_mut().expect("ensure_buffers created the pool");
            let canvas = buffers[buffer_index]
                .canvas(pool)
                .expect("selected buffer must be free");
            let mut target = Target {
                pixels: canvas,
                width: width as usize,
                height: height as usize,
                stride: stride as usize,
            };
            snapshot.draw_level(level, &mut target);
        }
        if let Err(err) = self.buffers[buffer_index].attach_to(&self.surface) {
            self.fail(&format!("shm attach: {err}"));
            return;
        }
        self.surface.damage_buffer(0, 0, width, height);
        self.surface
            .frame(&self.qh, FrameCallbackData(self.surface.clone()));
        self.layer.commit();
        self.pacing.committed();
        if let Some(animation) = self.close_animation.as_mut() {
            animation.next_level += 1;
        }
        // Hold each level (including the final one) for one STEP; the next
        // tick stops the loop once next_level reaches LEVELS.len().
        self.schedule_close_animation_tick(pixelate::STEP);
    }

    /// Runs one egui pass and returns tessellated primitives and texture
    /// changes for the renderer.
    fn render_egui(
        &mut self,
        ctl: &mut Control,
    ) -> (Vec<egui::ClippedPrimitive>, egui::TexturesDelta) {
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
            time: Some(self.start.elapsed().as_secs_f64()),
            events: self.events.drain(..).collect(),
            ..Default::default()
        };

        self.egui_ctx.begin_pass(raw_input);
        self.app.update(&self.egui_ctx, ctl);
        let output = self.egui_ctx.end_pass();
        if let Some(rect) = ctl.cursor_rect {
            if let Some(text_input) = &self.text_input {
                let (x, y, width, height) = cursor_rectangle(rect);
                text_input.set_cursor_rectangle(x, y, width, height);
                text_input.commit();
            }
        }
        let primitives = self.egui_ctx.tessellate(output.shapes, ppp);
        (primitives, output.textures_delta)
    }

    /// Logs a fatal rendering/surface error and stops the event loop.
    fn fail(&mut self, message: &str) {
        eprintln!("jarul: {message}");
        self.exit_code = 1;
        self.loop_signal.stop();
    }

    /// Closes after [`FOCUS_LOSS_GRACE`] unless keyboard focus comes back.
    fn schedule_close_on_focus_loss(&mut self) {
        if self.focus_loss_pending {
            return;
        }
        self.focus_loss_pending = true;
        let timer = Timer::from_duration(FOCUS_LOSS_GRACE);
        let _ = self.loop_handle.insert_source(timer, |_, _, state| {
            if state.focus_loss_pending && !state.keyboard_focus {
                state.close_with_default();
            }
            state.focus_loss_pending = false;
            TimeoutAction::Drop
        });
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
        if pressed && !self.text_input_committed {
            if let Some(text) = event.utf8.as_deref().and_then(printable_text) {
                self.events.push_back(egui::Event::Text(text));
            }
        }
        self.dirty = true;
    }

    fn push_pointer_button(&mut self, pos: (f64, f64), button: u32, pressed: bool) {
        let button = match button {
            BTN_LEFT => egui::PointerButton::Primary,
            BTN_RIGHT => egui::PointerButton::Secondary,
            BTN_MIDDLE => egui::PointerButton::Middle,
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

/// Text worth sending to egui as typed input, or `None` if there is none.
///
/// Wayland reports control characters as the "text" of keys like Backspace
/// (`\x08`), Tab (`\t`), Escape (`\x1b`) and Enter (`\r`). egui would insert
/// them into the search box as invisible characters, which silently breaks
/// matching (for example, `bl` + Backspace left `b\x08`). Those keys already
/// arrive as `Key` events, so the text is dropped.
fn printable_text(text: &str) -> Option<String> {
    let printable: String = text.chars().filter(|c| !c.is_control()).collect();
    (!printable.is_empty()).then_some(printable)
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
            if let Some(text) = printable_text(&text) {
                state.events.push_back(egui::Event::Text(text));
            }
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
            self.surface.set_buffer_scale(new_factor.max(1));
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
        self.pacing.frame_done();
        if self.dirty && self.close_animation.is_none() {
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
        // The compositor destroyed the surface: nothing left to animate.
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
            self.surface.set_buffer_scale(self.scale.max(1.0) as i32);
            self.request_redraw();
        } else {
            // A resize is picked up by ensure_buffers on the next draw.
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
            self.focus_loss_pending = false;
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
            self.schedule_close_on_focus_loss();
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
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    source,
                    ..
                } => {
                    if let Some(source) = source {
                        // Sent just before the axis values of the same frame.
                        self.scroll_is_wheel = !matches!(
                            source,
                            wl_pointer::AxisSource::Finger | wl_pointer::AxisSource::Continuous
                        );
                    }
                    if horizontal.absolute != 0.0 || vertical.absolute != 0.0 {
                        let speed = self.app.scroll_speed();
                        self.events.push_back(egui::Event::MouseWheel {
                            unit: egui::MouseWheelUnit::Point,
                            delta: egui::vec2(
                                scroll_delta(horizontal.absolute, self.scroll_is_wheel, speed),
                                scroll_delta(vertical.absolute, self.scroll_is_wheel, speed),
                            ),
                            modifiers: self.egui_modifiers(),
                        });
                        self.dirty = true;
                    }
                }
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
        &mut self.registry_state
    }
    registry_handlers![SeatState, OutputState];
}

sctk::delegate_dispatch2!(State);

#[cfg(test)]
mod tests {
    use super::{
        buffer_layout, close_animation_expired, cursor_rectangle, printable_text, scroll_delta,
        FramePacing, CLOSE_ANIMATION_TIMEOUT,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn frame_pacing_allows_one_outstanding_commit() {
        let mut pacing = FramePacing::default();
        assert!(pacing.may_commit());
        pacing.committed();
        assert!(!pacing.may_commit());
        pacing.frame_done();
        assert!(pacing.may_commit());
    }

    #[test]
    fn frame_done_always_clears_pending() {
        let mut pacing = FramePacing::default();
        pacing.committed();
        pacing.frame_done();
        pacing.frame_done();
        assert!(pacing.may_commit());
    }

    #[test]
    fn close_animation_wait_is_bounded() {
        let now = Instant::now();
        assert!(!close_animation_expired(now, now));
        assert!(!close_animation_expired(
            now - Duration::from_millis(100),
            now
        ));
        assert!(close_animation_expired(now - CLOSE_ANIMATION_TIMEOUT, now));
    }

    #[test]
    fn buffer_layout_scales_logical_size_to_physical_pixels() {
        assert_eq!(buffer_layout((720, 520), 1.0), Ok((720, 520, 2880)));
        assert_eq!(buffer_layout((720, 520), 2.0), Ok((1440, 1040, 5760)));
        assert_eq!(buffer_layout((1, 1), 1.0), Ok((1, 1, 4)));
    }

    #[test]
    fn cursor_rectangle_uses_surface_local_logical_units() {
        let rect = egui::Rect::from_min_size(egui::pos2(10.4, 20.6), egui::vec2(100.2, 34.0));
        assert_eq!(cursor_rectangle(rect), (10, 21, 100, 34));
    }

    #[test]
    fn wheel_scroll_is_scaled_and_flipped() {
        assert_eq!(scroll_delta(10.0, true, 4.0), -40.0);
        assert_eq!(scroll_delta(-10.0, true, 4.0), 40.0);
    }

    #[test]
    fn touchpad_scroll_is_not_scaled() {
        assert_eq!(scroll_delta(10.0, false, 4.0), -10.0);
    }

    #[test]
    fn letters_and_symbols_pass_through() {
        assert_eq!(printable_text("a").as_deref(), Some("a"));
        assert_eq!(printable_text(":").as_deref(), Some(":"));
        assert_eq!(printable_text("é").as_deref(), Some("é"));
    }

    #[test]
    fn control_characters_are_dropped() {
        for control in ["\u{8}", "\t", "\u{1b}", "\r", "\n", "\u{7f}"] {
            assert_eq!(printable_text(control), None, "{control:?}");
        }
    }

    #[test]
    fn controls_are_stripped_from_mixed_text() {
        assert_eq!(printable_text("a\u{8}b").as_deref(), Some("ab"));
    }
}
