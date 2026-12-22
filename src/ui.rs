//! Browser cards on a GPUI canvas. The foreground pump outlives the board
//! until CEF has acknowledged all closes.

use crate::{
    browser::{Fixture, Instance},
    cef_adapter::{Frames, MAX_PUMP_INTERVAL, PumpSchedule, Runtime, Viewport},
};
use cef::{
    BrowserHost, DomKey, ImplBrowserHost, KeyEventType, KeyboardInputEvent, MouseButtonType,
};
use gpui::{
    AppContext, BackgroundExecutor, BorderStyle, Bounds, ClickEvent, Context, Corners, FocusHandle,
    ImageId, InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, PathBuilder, Pixels,
    QuitMode, Render, StatefulInteractiveElement, Styled, TitlebarOptions, Window, WindowBounds,
    WindowOptions, canvas, div, fill, outline, point, px, rgb, size,
};
use ramify::{
    canvas::{Camera, Point, Rect},
    domain::{Board, DragId, DragOutcome, NodeId},
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    future::{Future, poll_fn},
    pin::Pin,
    process::ExitCode,
    rc::Rc,
    sync::Arc,
    task::Poll,
    time::{Duration, Instant},
};

const STARTUP_LIMIT: Duration = Duration::from_secs(8);
const SMOKE_DURATION: Duration = Duration::from_secs(7);
const PAD: f32 = 16.;
const BAR: f32 = 36.;
const CARD_BAR: f64 = 24.;
const BUTTONS: [MouseButton; 3] = [MouseButton::Left, MouseButton::Middle, MouseButton::Right];
type SharedRuntime = Rc<RefCell<Option<Runtime>>>;

pub(crate) fn run() -> ExitCode {
    let fixture = match Fixture::from_env() {
        Ok(fixture) => fixture,
        Err(error) => {
            eprintln!("Ramify browser: {error}");
            return ExitCode::FAILURE;
        }
    };
    let smoke = std::env::args_os()
        .skip(1)
        .any(|arg| arg == "--browser-smoke");
    let drag_smoke = std::env::args_os().skip(1).any(|arg| arg == "--drag-smoke");
    let zoom = if std::env::args_os().skip(1).any(|arg| arg == "--zoom-50") {
        0.5
    } else {
        1.
    };
    let runtime: SharedRuntime = Rc::default();
    let outcome = Rc::new(Cell::new(ExitCode::FAILURE));
    gpui_platform::application()
        .with_quit_mode(QuitMode::Explicit)
        .run({
            let runtime = runtime.clone();
            let outcome = outcome.clone();
            move |cx| {
                if !matches!(cx.compositor_name(), "Wayland" | "X11") {
                    eprintln!("Ramify browser needs Wayland or X11");
                    cx.quit();
                    return;
                }
                let close = Rc::new(Cell::new(false));
                let title = "Ramify — local browser";
                let bounds = Bounds::centered(None, size(px(800.), px(680.)), cx);
                let window = cx.open_window(
                    WindowOptions {
                        titlebar: Some(TitlebarOptions {
                            title: Some(title.into()),
                            ..Default::default()
                        }),
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    {
                        let runtime = runtime.clone();
                        let close = close.clone();
                        move |window, cx| {
                            window.on_window_should_close(cx, move |_, _| {
                                close.set(true);
                                false
                            });
                            cx.new(|cx| CardView::new(runtime, fixture, zoom, window, cx))
                        }
                    },
                );
                cx.spawn(async move |cx| {
                    let window = match window.await {
                        Ok(window) => window,
                        Err(error) => {
                            eprintln!("Ramify browser window: {error}");
                            cx.update(|cx| cx.quit());
                            return;
                        }
                    };
                    cx.update(|cx| {
                        eprintln!(
                            "GPUI browser window opened: backend={}",
                            cx.compositor_name()
                        )
                    });
                    let schedule = Arc::new(PumpSchedule::default());
                    match Runtime::start(fixture, schedule.clone()) {
                        Ok(cef) => *runtime.borrow_mut() = Some(cef),
                        Err(error) => {
                            eprintln!("Ramify browser initialization: {error}");
                            cx.update(|cx| cx.quit());
                            return;
                        }
                    }
                    let started = Instant::now();
                    let mut diagnostic = drag_smoke.then(DragSmoke::default);
                    let mut drag_smoke_passed = false;
                    let mut failure = None;
                    let mut closing_at = None;
                    let mut warned = false;
                    loop {
                        let last_pump = Instant::now();
                        runtime.borrow_mut().as_mut().unwrap().pump();
                        if closing_at.is_none() {
                            let mut painted = 0;
                            if !close.get() {
                                let update = window.update(cx, |view, window, cx| {
                                    let painted = view.tick(window, cx)?;
                                    let done = diagnostic
                                        .as_mut()
                                        .map_or(Ok(false), |probe| probe.tick(view, window, cx))?;
                                    Ok((painted, done))
                                });
                                match update {
                                    Ok(Ok((frames, done))) => {
                                        painted = frames;
                                        if done {
                                            drag_smoke_passed = true;
                                            close.set(true);
                                        }
                                    }
                                    Ok(Err(error)) => failure = Some(error),
                                    Err(_) => {
                                        close.set(true);
                                    }
                                }
                            }
                            let elapsed = started.elapsed();
                            if drag_smoke && !close.get() && elapsed >= Duration::from_secs(14) {
                                failure.get_or_insert("real CEF drag smoke timed out");
                            } else if smoke && !drag_smoke && elapsed >= SMOKE_DURATION {
                                if painted < 2 {
                                    failure
                                        .get_or_insert("no two fixture frames reached GPUI paint");
                                }
                                close.set(true);
                            } else if elapsed >= STARTUP_LIMIT
                                && !runtime.borrow().as_ref().unwrap().ready()
                            {
                                failure.get_or_insert("no CEF context-initialized callback");
                            }
                            if close.get() || failure.is_some() {
                                if drag_smoke && !drag_smoke_passed {
                                    failure.get_or_insert(
                                        "real CEF drag smoke aborted before validation",
                                    );
                                }
                                let _ = window.update(cx, |view, _, cx| view.cancel_pointer(cx));
                                runtime.borrow_mut().as_mut().unwrap().close_all();
                                closing_at = Some(Instant::now());
                            }
                        }
                        if let Some(closing_at) = closing_at {
                            if runtime.borrow_mut().as_mut().unwrap().finish_close() {
                                if let Some(error) = failure {
                                    eprintln!("Ramify browser: {error}");
                                } else {
                                    outcome.set(ExitCode::SUCCESS);
                                }
                                cx.update(|cx| cx.quit());
                                return;
                            }
                            if !warned && closing_at.elapsed() >= Duration::from_secs(5) {
                                eprintln!(
                                    "CEF still waiting for OnBeforeClose; not shutting down early"
                                );
                                warned = true;
                            }
                        }
                        wait_for_pump(cx.background_executor(), &schedule, last_pump).await;
                    }
                })
                .detach();
            }
        });
    // If the platform returned unexpectedly, drop the runtime on its owning
    // thread and let it drain CEF before the process exits.
    drop(runtime.borrow_mut().take());
    outcome.get()
}

async fn wait_for_pump(executor: &BackgroundExecutor, schedule: &PumpSchedule, last: Instant) {
    let fallback = last + MAX_PUMP_INTERVAL;
    // Even a stream of zero-delay requests must give GPUI time for input and paint.
    let not_before = Instant::now() + Duration::from_millis(1);
    let mut timer = None;
    poll_fn(|cx| {
        let Some(deadline) = schedule.wait_until(fallback, not_before, cx.waker()) else {
            return Poll::Ready(());
        };
        let (armed, task) = timer.get_or_insert_with(|| {
            (
                deadline,
                executor.timer(deadline.saturating_duration_since(Instant::now())),
            )
        });
        if *armed != deadline {
            *armed = deadline;
            *task = executor.timer(deadline.saturating_duration_since(Instant::now()));
        }
        if Pin::new(task).poll(cx).is_ready() {
            // Recheck the mailbox: the callback may have replaced this deadline.
            timer = None;
            cx.waker().wake_by_ref();
        }
        Poll::Pending
    })
    .await
}

#[derive(Default)]
struct PaintEvidence {
    last: Option<ImageId>,
    count: u32,
}

#[derive(Default)]
struct CardState {
    instance: Option<Instance>,
    revision: Option<u64>,
    evidence: Rc<RefCell<PaintEvidence>>,
}

#[derive(Clone, Copy)]
struct Press {
    node: NodeId,
    instance: Instance,
    buttons: u32,
    last: gpui::Point<Pixels>,
}

struct CardView {
    runtime: SharedRuntime,
    board: Board,
    start_url: Option<String>,
    cards: HashMap<NodeId, CardState>,
    zoom: f64,
    area: Rc<Cell<Bounds<Pixels>>>,
    focus: FocusHandle,
    focused: Option<NodeId>,
    hover: Option<NodeId>,
    press: Option<Press>,
    drag: Option<DragId>,
}

impl CardView {
    fn new(
        runtime: SharedRuntime,
        fixture: Fixture,
        zoom: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        cx.on_focus(&focus, window, |view, window, cx| {
            view.sync_focus(window, cx)
        })
        .detach();
        cx.on_blur(&focus, window, |view, window, cx| {
            view.sync_focus(window, cx)
        })
        .detach();
        cx.observe_window_activation(window, |view, window, cx| view.sync_focus(window, cx))
            .detach();
        Self {
            runtime,
            board: Board::default(),
            start_url: Some(fixture.start_url()),
            cards: HashMap::new(),
            zoom,
            area: Rc::default(),
            focus,
            focused: None,
            hover: None,
            press: None,
            drag: None,
        }
    }

    fn tick(&mut self, window: &Window, cx: &mut Context<Self>) -> Result<u32, &'static str> {
        self.observe_drag(cx);
        let mut guard = self.runtime.borrow_mut();
        let runtime = guard.as_mut().unwrap();
        let board_size = self.area.get().size;
        if runtime.ready()
            && board_size.width > px(0.)
            && board_size.height > px(0.)
            && let Some(url) = self.start_url.take()
        {
            self.board
                .add_card(
                    url,
                    Rect {
                        origin: Point::new(0., 0.),
                        width: (f64::from(f32::from(board_size.width)) * 0.54)
                            .floor()
                            .clamp(240., 520.),
                        height: (f64::from(f32::from(board_size.height)) * 0.57)
                            .floor()
                            .clamp(270., 560.),
                    },
                )
                .ok_or("could not create first card")?;
        }
        let mut closed = Vec::new();
        let mut painted = 0;
        for card in self.board.cards() {
            let state = self.cards.entry(card.id).or_default();
            let viewport = Viewport {
                width: card.bounds.width as i32,
                height: (card.bounds.height - CARD_BAR) as i32,
                scale: window.scale_factor().clamp(0.5, 5.),
            };
            if state.instance.is_none() && runtime.ready() {
                state.instance = Some(runtime.open(card.id, &card.url, viewport)?);
            }
            if let Some(browser) = state.instance {
                runtime.resize(browser, viewport);
                if let Some(frames) = runtime.frames(browser) {
                    if state.revision != Some(frames.revision) {
                        state.revision = Some(frames.revision);
                        cx.notify();
                    }
                    painted += state.evidence.borrow().count;
                } else {
                    closed.push(card.id);
                }
            }
        }
        // A windowless browser can also close itself. Never revive that generation.
        drop(guard);
        for node in closed {
            self.remove_card(node, cx);
        }
        Ok(painted)
    }

    fn instance(&self, node: NodeId) -> Option<Instance> {
        self.cards.get(&node)?.instance
    }

    fn host(&self, node: NodeId) -> Option<BrowserHost> {
        self.runtime.borrow().as_ref()?.host(self.instance(node)?)
    }

    fn sync_focus(&mut self, window: &Window, cx: &mut Context<Self>) {
        let active = window.is_window_active() && self.focus.is_focused(window);
        if !active {
            self.cancel_pointer(cx);
        }
        if let Some(host) = self.focused.and_then(|node| self.host(node)) {
            host.set_focus(i32::from(active));
        }
    }

    fn camera(&self) -> Camera {
        board_camera(self.area.get(), self.zoom)
    }

    fn bounds(&self, node: NodeId) -> Option<Rect> {
        self.board
            .cards()
            .iter()
            .find(|card| card.id == node)
            .map(|card| card.bounds)
    }

    fn hit(&self, position: gpui::Point<Pixels>) -> Option<(NodeId, Point)> {
        let world = self.camera().visible_world_at(world_point(position))?;
        Some((self.board.card_at(world)?, world))
    }

    fn mouse(
        &self,
        node: NodeId,
        position: gpui::Point<Pixels>,
        modifiers: Modifiers,
        buttons: u32,
    ) -> Option<cef::MouseEvent> {
        let local = self
            .camera()
            .window_to_content(world_point(position), content_origin(self.bounds(node)?));
        Some(cef::MouseEvent {
            x: local.x.floor() as i32,
            y: local.y.floor() as i32,
            modifiers: flags(modifiers) | buttons,
        })
    }

    fn observe_drag(&mut self, cx: &mut Context<Self>) {
        if self.drag.is_some() {
            return;
        }
        let Some(press) = self.press else { return };
        let Some(url) = self
            .runtime
            .borrow()
            .as_ref()
            .and_then(|cef| cef.take_drag(press.instance))
        else {
            return;
        };
        self.drag = self.board.begin_drag(press.node, url);
        if self.drag.is_none() {
            self.cancel_pointer(cx);
        }
        cx.notify();
    }

    fn end_pointer(&mut self, position: gpui::Point<Pixels>, drop: bool, cx: &mut Context<Self>) {
        let Some(press) = self.press.take() else {
            return;
        };
        let mut dropped = false;
        if let Some(drag) = self.drag.take() {
            let finish = if drop {
                self.board
                    .drop_drag(drag, self.camera(), world_point(position))
            } else {
                self.board.cancel_drag(drag)
            };
            if let Some(finish) = finish
                && let DragOutcome::Dropped { target } = finish.outcome
            {
                dropped = true;
                let origin = self.bounds(target).unwrap().origin;
                eprintln!(
                    "Board link dropped: source={:?}, target={target:?}, world=({:.1},{:.1}), edges={}",
                    press.node,
                    origin.x,
                    origin.y,
                    self.board.edges().len()
                );
            }
        }
        if let Some(cef) = self.runtime.borrow().as_ref() {
            let local = self
                .mouse(press.node, position, Modifiers::default(), 0)
                .map_or((0, 0), |event| (event.x, event.y));
            if !cef.finish_drag(press.instance, local, dropped)
                && let Some(host) = cef.host(press.instance)
            {
                host.send_capture_lost_event();
            }
        }
        self.hover = None;
        cx.notify();
    }

    fn cancel_pointer(&mut self, cx: &mut Context<Self>) {
        if let Some(press) = self.press {
            self.end_pointer(press.last, false, cx);
        }
    }

    fn pointer_exit(
        &mut self,
        position: gpui::Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        if let Some(node) = self.hover.take()
            && let Some(host) = self.host(node)
        {
            host.send_mouse_move_event(self.mouse(node, position, modifiers, 0).as_ref(), 1);
        }
        self.cancel_pointer(cx);
    }

    fn remove_card(&mut self, node: NodeId, cx: &mut Context<Self>) {
        if self.press.is_some_and(|press| press.node == node) {
            self.cancel_pointer(cx);
        }
        if let Some(instance) = self.cards.remove(&node).and_then(|state| state.instance)
            && let Some(cef) = self.runtime.borrow().as_ref()
        {
            cef.close(instance);
        }
        let _ = self.board.remove_card(node);
        self.focused = self.focused.filter(|&focused| focused != node);
        self.hover = self.hover.filter(|&hover| hover != node);
        cx.notify();
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.observe_drag(cx);
        let Some((button, flag)) = mouse_button(event.button) else {
            return;
        };
        let Some((node, world)) = self.hit(event.position) else {
            return;
        };
        if world.y < content_origin(self.bounds(node).unwrap()).y {
            let rect = self.bounds(node).unwrap();
            if event.button == MouseButton::Left && world.x >= rect.origin.x + rect.width - CARD_BAR
            {
                self.remove_card(node, cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.drag.is_some() || self.press.is_some_and(|press| press.node != node) {
            return;
        }
        let (Some(host), Some(instance)) = (self.host(node), self.instance(node)) else {
            return;
        };
        if self.focused != Some(node) {
            if let Some(old) = self.focused.and_then(|node| self.host(node)) {
                old.set_focus(0);
            }
            self.focused = Some(node);
        }
        self.focus.focus(window, cx);
        host.set_focus(1);
        let buttons = self.press.map_or(0, |press| press.buttons) | flag;
        self.press = Some(Press {
            node,
            instance,
            buttons,
            last: event.position,
        });
        host.send_mouse_click_event(
            Some(
                &self
                    .mouse(node, event.position, event.modifiers, buttons)
                    .unwrap(),
            ),
            button,
            0,
            event.click_count as i32,
        );
        cx.stop_propagation();
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.observe_drag(cx);
        let (Some(mut press), Some((button, flag))) = (self.press, mouse_button(event.button))
        else {
            return;
        };
        if press.buttons & flag == 0 {
            return;
        }
        if self.drag.is_some() {
            if flag == LEFT_DOWN {
                self.end_pointer(event.position, true, cx);
            }
        } else {
            press.buttons &= !flag;
            press.last = event.position;
            self.press = (press.buttons != 0).then_some(press);
            if let Some(cef) = self.runtime.borrow().as_ref()
                && let Some(mouse) =
                    self.mouse(press.node, event.position, event.modifiers, press.buttons)
            {
                let ended =
                    flag == LEFT_DOWN && cef.finish_drag(press.instance, (mouse.x, mouse.y), false);
                if !ended && let Some(host) = cef.host(press.instance) {
                    host.send_mouse_click_event(Some(&mouse), button, 1, event.click_count as i32);
                }
            }
        }
        cx.stop_propagation();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.observe_drag(cx);
        if let Some(press) = &mut self.press {
            press.last = event.position;
            let press = *press;
            if event.pressed_button.is_none() {
                self.cancel_pointer(cx);
            } else if self.drag.is_some() {
                cx.notify();
                cx.stop_propagation();
            } else if let Some(cef) = self.runtime.borrow().as_ref()
                && let Some(mouse) =
                    self.mouse(press.node, event.position, event.modifiers, press.buttons)
                && let Some(host) = cef.host(press.instance)
            {
                if press.buttons & LEFT_DOWN != 0 {
                    cef.arm_drag(press.instance, (mouse.x, mouse.y));
                }
                host.send_mouse_move_event(Some(&mouse), 0);
            }
            return;
        }
        let next = self
            .hit(event.position)
            .and_then(|(node, p)| (p.y >= content_origin(self.bounds(node)?).y).then_some(node));
        if let Some(old) = self.hover.filter(|old| Some(*old) != next)
            && let Some(host) = self.host(old)
        {
            host.send_mouse_move_event(
                self.mouse(old, event.position, event.modifiers, 0).as_ref(),
                1,
            );
        }
        self.hover = next;
        if let Some(node) = next
            && let Some(host) = self.host(node)
        {
            host.send_mouse_move_event(
                self.mouse(node, event.position, event.modifiers, 0)
                    .as_ref(),
                0,
            );
        }
    }

    fn key(&self, key: &Keystroke, down: bool, repeat: bool, prefer_text: bool) {
        let Some(host) = self.focused.and_then(|node| self.host(node)) else {
            return;
        };
        let text = if prefer_text
            || !(key.modifiers.control || key.modifiers.alt || key.modifiers.platform)
        {
            key.key_char.as_deref()
        } else {
            None
        };
        let (code, dom_key) = key_identity(&key.key, text);
        let modifier_flags = flags(key.modifiers)
            | self.press.map_or(0, |p| p.buttons)
            | if repeat { IS_REPEAT } else { 0 };
        let mut event = KeyboardInputEvent {
            type_: if down {
                KeyEventType::RAWKEYDOWN
            } else {
                KeyEventType::KEYUP
            },
            modifiers: modifier_flags,
            windows_key_code: code,
            dom_key,
            text: utf16_buffer(text),
            unmodified_text: utf16_buffer(if key.key.len() == 1 {
                Some(&key.key)
            } else {
                None
            }),
            ..Default::default()
        };
        host.send_keyboard_event(Some(&event));
        if down && event.text[0] != 0 {
            event.type_ = KeyEventType::CHAR;
            event.windows_key_code = event.text[0].into();
            host.send_keyboard_event(Some(&event));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.observe_drag(cx);
        if event.keystroke.key == "w"
            && event.keystroke.modifiers.control
            && let Some(node) = self.focused
        {
            self.remove_card(node, cx);
        } else if event.keystroke.key == "escape" && self.press.is_some() {
            self.cancel_pointer(cx);
        } else {
            self.key(
                &event.keystroke,
                true,
                event.is_held,
                event.prefer_character_input,
            );
        }
        cx.stop_propagation();
    }
}

impl Render for CardView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let zoom = self.zoom;
        let area = self.area.clone();
        let runtime = self.runtime.borrow();
        let cards = self
            .board
            .cards()
            .iter()
            .map(|card| {
                let state = self.cards.get(&card.id);
                let frames = state
                    .and_then(|state| runtime.as_ref()?.frames(state.instance?))
                    .unwrap_or_default();
                (
                    card.id,
                    card.bounds,
                    frames,
                    state.map(|state| state.evidence.clone()),
                )
            })
            .collect::<Vec<_>>();
        let edges = self
            .board
            .edges()
            .iter()
            .filter_map(|edge| Some((self.bounds(edge.source)?, self.bounds(edge.target)?)))
            .collect::<Vec<_>>();
        let preview = self
            .drag
            .and(self.press)
            .and_then(|press| Some((self.bounds(press.node)?, press.last)))
            .filter(|(_, position)| {
                self.camera()
                    .visible_world_at(world_point(*position))
                    .is_some_and(|p| self.board.card_at(p).is_none())
            });
        let focused = self.focused;
        let painted = canvas(
            move |bounds, _, _| area.set(bounds),
            move |bounds, (), window, _| {
                let camera = board_camera(bounds, zoom);
                let blue = rgb(0x71b5e8);
                for (from, to) in edges {
                    draw_line(
                        window,
                        pixel_point(camera.world_to_window(center(from))),
                        pixel_point(camera.world_to_window(center(to))),
                        blue,
                    );
                }
                if let Some((source, position)) = preview {
                    draw_line(
                        window,
                        pixel_point(camera.world_to_window(center(source))),
                        position,
                        blue,
                    );
                }
                for (id, rect, frames, evidence) in cards {
                    let area = screen_rect(camera, rect, zoom);
                    let header = Bounds::new(
                        area.origin,
                        size(area.size.width, px((CARD_BAR * zoom) as f32)),
                    );
                    let content = screen_rect(
                        camera,
                        Rect {
                            origin: content_origin(rect),
                            height: rect.height - CARD_BAR,
                            ..rect
                        },
                        zoom,
                    );
                    window.paint_quad(fill(
                        header,
                        rgb(if focused == Some(id) {
                            0x426486
                        } else {
                            0x36434f
                        }),
                    ));
                    let close = header.top_right()
                        + point(-header.size.height / 2., header.size.height / 2.);
                    let d = px((4. * zoom) as f32);
                    draw_line(
                        window,
                        close - point(d, d),
                        close + point(d, d),
                        rgb(0xffffff),
                    );
                    draw_line(
                        window,
                        close + point(-d, d),
                        close + point(d, -d),
                        rgb(0xffffff),
                    );
                    paint_frame(window, id, content, zoom, frames, evidence);
                }
                if let Some((source, position)) = preview {
                    let rect = Rect {
                        origin: camera.window_to_world(world_point(position)),
                        ..source
                    };
                    window.paint_quad(outline(
                        screen_rect(camera, rect, zoom),
                        blue,
                        BorderStyle::default(),
                    ));
                }
            },
        )
        .size_full();

        let content = div()
            .id("board")
            .flex_1()
            .w_full()
            .overflow_hidden()
            .child(painted);
        let mut root = div()
            .id("browser-board")
            .size_full()
            .p(px(PAD))
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(0x20242a))
            .text_color(rgb(0xffffff))
            .track_focus(&self.focus)
            .on_any_mouse_down(cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_exit(cx.listener(|view, event: &gpui::MouseExitEvent, _, cx| {
                view.pointer_exit(event.position, event.modifiers, cx);
            }))
            .on_hover(cx.listener(|view, inside: &bool, window, cx| {
                if !inside {
                    view.pointer_exit(window.mouse_position(), window.modifiers(), cx);
                }
            }))
            .on_scroll(cx.listener(|view, event: &gpui::ScrollEvent, _, cx| {
                if view.drag.is_none()
                    && view.scroll(
                        event.position,
                        event.modifiers,
                        event.delta.pixel_delta(px(40.)),
                        event.delta.precise(),
                    )
                {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(|view, event: &KeyUpEvent, _, cx| {
                view.key(&event.keystroke, false, false, false);
                cx.stop_propagation();
            }));
        for button in BUTTONS {
            root = root
                .on_mouse_up(button, cx.listener(Self::mouse_up))
                .on_mouse_up_out(button, cx.listener(Self::mouse_up));
        }
        root.child(
            div()
                .h(px(BAR))
                .flex()
                .items_center()
                .gap(px(12.))
                .on_mouse_down(MouseButton::Left, |_, window, cx| window.blur(cx))
                .child(format!(
                    "Loopback fixture · camera {:.0}%",
                    self.zoom * 100.
                ))
                .child(
                    div()
                        .id("zoom-50")
                        .px(px(6.))
                        .bg(rgb(0x3a4653))
                        .child("50%")
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            view.zoom = 0.5;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("zoom-100")
                        .px(px(6.))
                        .bg(rgb(0x3a4653))
                        .child("100%")
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            view.zoom = 1.;
                            cx.notify();
                        })),
                ),
        )
        .child(content)
    }
}

impl CardView {
    fn scroll(
        &self,
        position: gpui::Point<Pixels>,
        modifiers: Modifiers,
        delta: gpui::Point<Pixels>,
        precise: bool,
    ) -> bool {
        let Some((node, local)) = self.hit(position) else {
            return false;
        };
        if local.y < content_origin(self.bounds(node).unwrap()).y {
            return false;
        }
        let Some(host) = self.host(node) else {
            return false;
        };
        let mut mouse = self.mouse(node, position, modifiers, 0).unwrap();
        if precise {
            mouse.modifiers |= PRECISION_SCROLLING;
        }
        host.send_mouse_wheel_event(
            Some(&mouse),
            f32::from(delta.x).round() as i32,
            f32::from(delta.y).round() as i32,
        );
        true
    }
}

fn paint_frame(
    window: &mut Window,
    node: NodeId,
    bounds: Bounds<Pixels>,
    zoom: f64,
    frames: Frames,
    evidence: Option<Rc<RefCell<PaintEvidence>>>,
) {
    window.paint_quad(fill(bounds, rgb(0xf0f0f0)));
    if let Some(view) = frames.view {
        match window.paint_image(bounds, bounds, Corners::default(), view.clone(), 0, false) {
            Ok(()) if frames.loaded => {
                if let Some(evidence) = evidence {
                    let mut evidence = evidence.borrow_mut();
                    if evidence.last != Some(view.id) {
                        evidence.last = Some(view.id);
                        evidence.count = evidence.count.saturating_add(1);
                        if evidence.count <= 2 {
                            eprintln!(
                                "GPUI painted fixture OSR frame {} for {node:?}: {:?}, camera={}%, scale={}",
                                evidence.count,
                                view.size(0),
                                zoom * 100.,
                                window.scale_factor()
                            );
                        }
                    }
                }
            }
            Ok(()) => {}
            Err(error) => eprintln!("GPUI OSR paint failed: {error}"),
        }
    }
    if let Some((rect, popup)) = frames.popup {
        let zoom = zoom as f32;
        let popup_bounds = Bounds::new(
            bounds.origin + point(px(rect.x as f32 * zoom), px(rect.y as f32 * zoom)),
            size(px(rect.width as f32 * zoom), px(rect.height as f32 * zoom)),
        );
        if let Err(error) =
            window.paint_image(bounds, popup_bounds, Corners::default(), popup, 0, false)
        {
            eprintln!("GPUI popup paint failed: {error}");
        }
    }
}

fn draw_line(
    window: &mut Window,
    from: gpui::Point<Pixels>,
    to: gpui::Point<Pixels>,
    color: gpui::Rgba,
) {
    let mut path = PathBuilder::stroke(px(2.));
    path.move_to(from);
    path.line_to(to);
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn world_point(p: gpui::Point<Pixels>) -> Point {
    Point::new(f32::from(p.x).into(), f32::from(p.y).into())
}

fn pixel_point(p: Point) -> gpui::Point<Pixels> {
    point(px(p.x as f32), px(p.y as f32))
}

fn content_origin(rect: Rect) -> Point {
    Point::new(rect.origin.x, rect.origin.y + CARD_BAR)
}

fn center(rect: Rect) -> Point {
    Point::new(
        rect.origin.x + rect.width / 2.,
        rect.origin.y + rect.height / 2.,
    )
}

fn screen_rect(camera: Camera, rect: Rect, zoom: f64) -> Bounds<Pixels> {
    Bounds::new(
        pixel_point(camera.world_to_window(rect.origin)),
        size(
            px((rect.width * zoom) as f32),
            px((rect.height * zoom) as f32),
        ),
    )
}

fn board_camera(bounds: Bounds<Pixels>, zoom: f64) -> Camera {
    Camera::new(
        Rect {
            origin: world_point(bounds.origin),
            width: f32::from(bounds.size.width).into(),
            height: f32::from(bounds.size.height).into(),
        },
        Point::new(0., 0.),
        zoom,
    )
    .expect("fixed valid camera zoom")
}

// Window-local test input reaches the same board handlers and CEF input methods
// as a real pointer. Never posts input to the compositor or manufactures an offer.
#[derive(Default)]
enum DragSmoke {
    #[default]
    Load,
    FindLink {
        attempt: u8,
    },
    Next {
        at: gpui::Point<Pixels>,
        attempt: u8,
        until: Instant,
    },
    Move {
        at: gpui::Point<Pixels>,
        attempt: u8,
    },
    Accept {
        at: gpui::Point<Pixels>,
        attempt: u8,
    },
    Hold {
        at: gpui::Point<Pixels>,
        until: Instant,
        source_y: f64,
    },
    Second {
        source_y: f64,
    },
    ReadTicks {
        source_y: f64,
    },
    SourceWheel {
        before: f64,
        target_y: f64,
        until: Instant,
        ticks: (u32, u32),
    },
    TargetWheel {
        source_y: f64,
        before: f64,
        until: Instant,
        ticks: (u32, u32),
    },
    AfterSourceClose {
        source: NodeId,
        target: NodeId,
        previous_tick: u32,
    },
}

impl DragSmoke {
    fn tick(
        &mut self,
        view: &mut CardView,
        window: &mut Window,
        cx: &mut Context<CardView>,
    ) -> Result<bool, &'static str> {
        let frames = |node| view.runtime.borrow().as_ref()?.frames(view.instance(node)?);
        if let Self::AfterSourceClose {
            source,
            target,
            previous_tick,
        } = *self
        {
            let frame = frames(target).ok_or("closing source also closed the target")?;
            if view.bounds(source).is_some() {
                return Ok(false);
            }
            if view.press.is_some()
                || view.drag.is_some()
                || view.board.cards().len() != 1
                || !view.board.edges().is_empty()
            {
                return Err("closing the drag source left stale gesture or graph state");
            }
            if frame.fixture_ticks.is_some_and(|tick| tick > previous_tick) {
                eprintln!(
                    "Drag smoke passed: target kept ticking after source closed during an accepted drag"
                );
                return Ok(true);
            }
            return Ok(false);
        }
        let Some(source) = view.board.cards().first().map(|card| card.id) else {
            return Ok(false);
        };
        let Some(instance) = view.instance(source) else {
            return Ok(false);
        };
        let Some(source_frame) = frames(source) else {
            return Ok(false);
        };
        let target = view.board.cards().get(1).map(|card| card.id);
        let press = |view: &mut CardView, at, window: &mut Window, cx: &mut Context<CardView>| {
            view.mouse_down(
                &MouseDownEvent {
                    position: at,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                },
                window,
                cx,
            );
        };
        let move_to = |view: &mut CardView, at, window: &mut Window, cx: &mut Context<CardView>| {
            view.mouse_move(
                &MouseMoveEvent {
                    position: at,
                    pressed_button: Some(MouseButton::Left),
                    ..Default::default()
                },
                window,
                cx,
            );
        };
        let release = |view: &mut CardView, at, window: &mut Window, cx: &mut Context<CardView>| {
            view.mouse_up(
                &MouseUpEvent {
                    position: at,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                },
                window,
                cx,
            );
        };
        let wheel = |view: &CardView, node| {
            let origin = content_origin(view.bounds(node).unwrap());
            let at = pixel_point(
                view.camera()
                    .world_to_window(Point::new(origin.x + 32., origin.y + 48.)),
            );
            view.scroll(at, Modifiers::default(), point(px(0.), px(-240.)), false)
        };
        let key = |view: &mut CardView,
                   key: &str,
                   control,
                   window: &mut Window,
                   cx: &mut Context<CardView>| {
            view.key_down(
                &KeyDownEvent {
                    keystroke: Keystroke {
                        key: key.into(),
                        key_char: None,
                        modifiers: Modifiers {
                            control,
                            ..Default::default()
                        },
                    },
                    is_held: false,
                    prefer_character_input: false,
                },
                window,
                cx,
            );
        };
        match *self {
            Self::Load
                if source_frame.loaded && view.cards[&source].evidence.borrow().count >= 2 =>
            {
                view.runtime.borrow().as_ref().unwrap().probe_link(instance);
                *self = Self::FindLink { attempt: 0 };
            }
            Self::FindLink { attempt } => {
                let Some((x, y)) = source_frame.probe else {
                    return Ok(false);
                };
                let origin = content_origin(view.bounds(source).unwrap());
                let at =
                    pixel_point(view.camera().world_to_window(Point::new(
                        origin.x + f64::from(x),
                        origin.y + f64::from(y),
                    )));
                if view.hit(at).map(|(node, _)| node) != Some(source) {
                    return Err("diagnostic image link is not visible");
                }
                eprintln!("Drag smoke: renderer located linked image at source-view=({x},{y})");
                press(view, at, window, cx);
                *self = Self::Move { at, attempt };
            }
            Self::Move { at, attempt } => {
                move_to(
                    view,
                    at + point(px(24. * view.zoom as f32), px(0.)),
                    window,
                    cx,
                );
                *self = Self::Accept { at, attempt };
            }
            Self::Next { at, attempt, until } if Instant::now() >= until => {
                view.mouse_move(
                    &MouseMoveEvent {
                        position: at,
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                press(view, at, window, cx);
                *self = Self::Move { at, attempt };
            }
            Self::Accept { at, attempt } if view.drag.is_some() => {
                if attempt == 4 {
                    let target = target.ok_or("diagnostic lost target before source close")?;
                    let previous_tick = frames(target)
                        .and_then(|frame| frame.fixture_ticks)
                        .ok_or("diagnostic lost target JS ticks")?;
                    // Enter CEF's close path without Ramify's card-close cleanup,
                    // so the active gesture must be cancelled by DoClose.
                    eprintln!("Drag smoke: closing source through CEF");
                    view.host(source)
                        .ok_or("diagnostic lost source host")?
                        .close_browser(1);
                    *self = Self::AfterSourceClose {
                        source,
                        target,
                        previous_tick,
                    };
                    return Ok(false);
                }
                if target.is_some() || !view.board.edges().is_empty() {
                    return Err("graph changed before release");
                }
                if attempt < 3 {
                    if attempt == 0 {
                        key(view, "escape", false, window, cx);
                    } else if attempt == 2 {
                        view.mouse_move(
                            &MouseMoveEvent {
                                position: at,
                                ..Default::default()
                            },
                            window,
                            cx,
                        );
                    }
                    release(view, at, window, cx);
                    if view.press.is_some() || view.drag.is_some() || view.board.cards().len() != 1
                    {
                        return Err("drag cancellation changed graph or retained pointer");
                    }
                    *self = Self::Next {
                        at,
                        attempt: attempt + 1,
                        until: Instant::now() + Duration::from_millis(250),
                    };
                } else {
                    let bounds = view.bounds(source).unwrap();
                    let at = pixel_point(
                        view.camera()
                            .world_to_window(Point::new(8., bounds.height + 16.)),
                    );
                    if view.camera().visible_world_at(world_point(at)).is_none()
                        || view.hit(at).is_some()
                    {
                        return Err("diagnostic has no visible drop background");
                    }
                    move_to(view, at, window, cx);
                    eprintln!("Drag smoke: holding over background before drop");
                    *self = Self::Hold {
                        at,
                        until: Instant::now() + Duration::from_secs(2),
                        source_y: source_frame.scroll_y,
                    };
                }
            }
            Self::Hold {
                at,
                until,
                source_y,
            } if Instant::now() >= until => {
                if view.board.cards().len() != 1 || !view.board.edges().is_empty() {
                    return Err("preview created a target");
                }
                release(view, at, window, cx);
                if view.board.cards().len() != 2 || view.board.edges().len() != 1 {
                    return Err("background drop did not create exactly one branch");
                }
                *self = Self::Second { source_y };
            }
            Self::Second { source_y } => {
                let target = target.ok_or("diagnostic lost target")?;
                let Some(target_instance) = view.instance(target) else {
                    return Ok(false);
                };
                if view.cards[&target].evidence.borrow().count < 2 {
                    return Ok(false);
                }
                if (source_y - source_frame.scroll_y).abs() > 0.5 {
                    return Err("drop changed source scroll");
                }
                let runtime = view.runtime.borrow();
                let cef = runtime.as_ref().unwrap();
                cef.probe_ticks(instance);
                cef.probe_ticks(target_instance);
                *self = Self::ReadTicks { source_y };
            }
            Self::ReadTicks { source_y } => {
                let target = target.ok_or("diagnostic lost target")?;
                let Some(target_frame) = frames(target) else {
                    return Ok(false);
                };
                let (Some(source_tick), Some(target_tick)) =
                    (source_frame.fixture_ticks, target_frame.fixture_ticks)
                else {
                    return Ok(false);
                };
                if !wheel(view, source) {
                    return Err("source is not scrollable at diagnostic point");
                }
                *self = Self::SourceWheel {
                    before: source_y,
                    target_y: target_frame.scroll_y,
                    until: Instant::now() + Duration::from_millis(650),
                    ticks: (source_tick, target_tick),
                };
            }
            Self::SourceWheel {
                before,
                target_y,
                until,
                ticks,
            } if Instant::now() >= until && source_frame.scroll_y > before + 1. => {
                let target = target.ok_or("diagnostic lost target")?;
                if frames(target).is_none_or(|frame| (frame.scroll_y - target_y).abs() > 0.5) {
                    return Err("source wheel also changed target scroll");
                }
                if !wheel(view, target) {
                    return Err("target is not scrollable at diagnostic point");
                }
                *self = Self::TargetWheel {
                    source_y: source_frame.scroll_y,
                    before: target_y,
                    until: Instant::now() + Duration::from_millis(650),
                    ticks,
                };
            }
            Self::TargetWheel {
                source_y,
                before,
                until,
                ticks,
            } if Instant::now() >= until => {
                let target_frame = frames(target.ok_or("diagnostic lost target")?)
                    .ok_or("diagnostic lost target frame")?;
                if target_frame.scroll_y > before + 1.
                    && source_frame
                        .fixture_ticks
                        .is_some_and(|tick| tick > ticks.0)
                    && target_frame
                        .fixture_ticks
                        .is_some_and(|tick| tick > ticks.1)
                {
                    if (source_frame.scroll_y - source_y).abs() > 0.5 {
                        return Err("target wheel also changed source scroll");
                    }
                    eprintln!(
                        "Drag smoke: both pages painted, ticked and scrolled independently (source y={}, target y={})",
                        source_frame.scroll_y, target_frame.scroll_y
                    );
                    view.runtime.borrow().as_ref().unwrap().probe_link(instance);
                    *self = Self::FindLink { attempt: 4 };
                }
            }
            _ => {}
        }
        Ok(false)
    }
}

// cef_types_input.h: cef_event_flags_t CEF_EVENTFLAG_* values.
const LEFT_DOWN: u32 = 1 << 4;
const MIDDLE_DOWN: u32 = 1 << 5;
const RIGHT_DOWN: u32 = 1 << 6;
const IS_REPEAT: u32 = 1 << 13;
const PRECISION_SCROLLING: u32 = 1 << 14;

fn flags(modifiers: Modifiers) -> u32 {
    (u32::from(modifiers.shift) << 1)
        | (u32::from(modifiers.control) << 2)
        | (u32::from(modifiers.alt) << 3)
        | (u32::from(modifiers.platform) << 7)
}

fn mouse_button(button: MouseButton) -> Option<(MouseButtonType, u32)> {
    Some(match button {
        MouseButton::Left => (MouseButtonType::LEFT, LEFT_DOWN),
        MouseButton::Middle => (MouseButtonType::MIDDLE, MIDDLE_DOWN),
        MouseButton::Right => (MouseButtonType::RIGHT, RIGHT_DOWN),
        _ => return None,
    })
}

fn key_identity(key: &str, text: Option<&str>) -> (i32, u32) {
    let (vk, named) = match key {
        "backspace" => (0x08, DomKey::BACKSPACE),
        "tab" => (0x09, DomKey::TAB),
        "enter" => (0x0d, DomKey::ENTER),
        "escape" => (0x1b, DomKey::ESCAPE),
        "space" => (0x20, DomKey::NONE),
        "pageup" => (0x21, DomKey::PAGE_UP),
        "pagedown" => (0x22, DomKey::PAGE_DOWN),
        "end" => (0x23, DomKey::END),
        "home" => (0x24, DomKey::HOME),
        "left" => (0x25, DomKey::ARROW_LEFT),
        "up" => (0x26, DomKey::ARROW_UP),
        "right" => (0x27, DomKey::ARROW_RIGHT),
        "down" => (0x28, DomKey::ARROW_DOWN),
        "delete" => (0x2e, DomKey::DEL),
        _ => {
            let vk = match key.as_bytes() {
                [byte] if byte.is_ascii_alphanumeric() => byte.to_ascii_uppercase().into(),
                _ => 0,
            };
            (vk, DomKey::NONE)
        }
    };
    let dom_key = if named != DomKey::NONE {
        named.get_raw()
    } else if let Some(character) = text.and_then(|text| text.chars().next()).or_else(|| {
        if key == "space" {
            Some(' ')
        } else {
            let mut chars = key.chars();
            chars.next().filter(|_| chars.next().is_none())
        }
    }) {
        DomKey::UNICODE_FLAG.get_raw() | character as u32
    } else {
        0
    };
    (vk, dom_key)
}

fn utf16_buffer(text: Option<&str>) -> [u16; 4] {
    let mut units = [0; 4];
    if let Some(text) = text {
        let mut n = 0;
        for character in text.chars() {
            let length = character.len_utf16();
            if character == '\0' || n + length >= units.len() {
                break;
            }
            character.encode_utf16(&mut units[n..n + length]);
            n += length;
        }
    }
    units
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_input_hits_the_same_content_at_both_zooms() {
        let origin = point(px(16.), px(53.));
        for zoom in [0.5, 1.] {
            let bounds = Bounds::new(origin, size(px(760. * zoom), px(608. * zoom)));
            let pointer = origin + point(px(234. * zoom), px(103. * zoom));
            assert_eq!(
                board_camera(bounds, zoom as f64)
                    .window_to_content(world_point(pointer), Point::new(0., 0.)),
                Point::new(234., 103.)
            );
        }
    }

    #[test]
    fn keyboard_text_is_terminated_and_never_splits_a_surrogate_pair() {
        assert_eq!(utf16_buffer(Some("Ж")), [0x416, 0, 0, 0]);
        assert_eq!(utf16_buffer(Some("🦀!")), [0xd83e, 0xdd80, 33, 0]);
        assert_eq!(utf16_buffer(Some("ab🦀")), [97, 98, 0, 0]);
        assert_eq!(key_identity("backspace", None).0, 8);
        assert_eq!(
            key_identity("a", Some("Ф")).1,
            DomKey::UNICODE_FLAG.get_raw() | 0x424
        );
    }
}
