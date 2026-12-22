//! Linux CEF process dispatch, software OSR and standalone diagnostic.
use crate::browser::{DragGate, Fixture, Instance, Registry};
use cef::*;
use gpui::RenderImage;
use ramify::domain::NodeId;
use std::{
    cell::Cell,
    collections::VecDeque,
    env, fs,
    path::{Path, PathBuf},
    process::ExitCode,
    ptr::null_mut,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::Waker,
    thread,
    time::{Duration, Instant},
};

const SIZE: i32 = 128;
const PAGE: &str = "data:text/html,%3Cmeta%20http-equiv%3D%22Content-Security-Policy%22%20content%3D%22default-src%20%27none%27%22%3E%3Cbody%20bgcolor%3D%22%233864a0%22%3E";
const BYPASS_SWITCHES: &[&str] = &[
    "no-sandbox",
    "disable-namespace-sandbox",
    "disable-setuid-sandbox",
    "disable-seccomp-filter-sandbox",
    "disable-gpu-sandbox",
    "no-zygote",
    "no-zygote-sandbox",
    "single-process",
    "disable-web-security",
    "allow-insecure-localhost",
    "ignore-certificate-errors",
    "ignore-certificate-errors-spki-list",
];

#[derive(Default)]
struct State {
    ready: AtomicBool,
    painted: AtomicBool,
    closed: AtomicBool,
    schedule: Option<Arc<PumpSchedule>>,
}

wrap_app! {
    struct SmokeApp { state: Arc<State> }
    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(SmokeProcess::new(self.state.clone()))
        }

        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(SmokeRenderer::new(Arc::new(AtomicBool::new(false))))
        }

        fn on_before_command_line_processing(
            &self,
            process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            if process_type.is_none_or(|kind| kind.to_string().is_empty())
                && let Some(line) = command_line
            {
                line.append_switch(Some(&CefString::from("disable-background-networking")));
                line.append_switch_with_value(
                    Some(&CefString::from("ozone-platform")),
                    Some(&CefString::from("x11")),
                );
                if self.state.schedule.is_some() {
                    line.append_switch(Some(&CefString::from("no-proxy-server")));
                    line.append_switch_with_value(
                        Some(&CefString::from("host-resolver-rules")),
                        Some(&CefString::from("MAP localhost 127.0.0.1")),
                    );
                }
                log_checked_switches("browser", line);
            }
        }
    }
}

wrap_render_process_handler! {
    struct SmokeRenderer { probed: Arc<AtomicBool> }
    impl RenderProcessHandler {
        fn on_context_created(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _context: Option<&mut V8Context>,
        ) {
            if frame.is_some_and(|frame| {
                let url = CefString::from(&frame.url()).to_string();
                frame.is_main() != 0
                    && (url == PAGE || Fixture::from_env().is_ok_and(|fixture| fixture.allows(&url)))
            }) && !self.probed.swap(true, Ordering::Relaxed) {
                // Linux zygote children can retain the zygote argv in /proc.
                // A short-lived named thread identifies the actual page renderer from the host.
                match thread::Builder::new().name("RamifyCefProbe".into()).spawn(|| {
                    thread::sleep(Duration::from_secs(3));
                }) {
                    Ok(_) => eprintln!("CEF diagnostic renderer identified by RamifyCefProbe"),
                    Err(error) => eprintln!("CEF renderer probe unavailable: {error}"),
                }
            }
        }
    }
}

wrap_browser_process_handler! {
    struct SmokeProcess { state: Arc<State> }
    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            self.state.ready.store(true, Ordering::Relaxed);
        }

        fn on_schedule_message_pump_work(&self, delay_ms: i64) {
            if let Some(schedule) = &self.state.schedule {
                schedule.request(delay_ms);
            }
        }

        fn on_before_child_process_launch(&self, command_line: Option<&mut CommandLine>) {
            if let Some(line) = command_line
                && CefString::from(&line.switch_value(Some(&CefString::from("type"))))
                    .to_string() == "renderer"
            {
                log_checked_switches("renderer", line);
            }
        }
    }
}

fn log_checked_switches(process: &str, line: &CommandLine) {
    let present: Vec<_> = BYPASS_SWITCHES
        .iter()
        .copied()
        .filter(|switch| line.has_switch(Some(&CefString::from(*switch))) != 0)
        .collect();
    eprintln!("CEF {process} command: checked bypass switches present={present:?}");
}

wrap_client! {
    struct SmokeClient { state: Arc<State> }
    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(SmokeRender::new(self.state.clone()))
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(SmokeLifeSpan::new(self.state.clone()))
        }
    }
}

wrap_render_handler! {
    struct SmokeRender { state: Arc<State> }
    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                *rect = Rect { x: 0, y: 0, width: SIZE, height: SIZE };
            }
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            kind: PaintElementType,
            _dirty: Option<&[Rect]>,
            buffer: *const u8,
            width: i32,
            height: i32,
        ) {
            if kind != PaintElementType::VIEW || buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let Some(offset) = (height as usize / 2)
                .checked_mul(width as usize)
                .and_then(|row| row.checked_add(width as usize / 2))
                .and_then(|pixel| pixel.checked_mul(4))
                .filter(|&offset| offset <= isize::MAX as usize - 4)
            else {
                return;
            };
            // SAFETY: CEF supplies width*height*4 BGRA bytes for this callback.
            // The center pixel is in bounds; no reference survives the callback.
            let pixel = unsafe { std::slice::from_raw_parts(buffer.add(offset), 4) };
            if pixel == [0xa0, 0x64, 0x38, 0xff] && !self.state.painted.swap(true, Ordering::Relaxed) {
                eprintln!("CEF OSR paint: {width}x{height}, diagnostic center pixel matched");
            }
        }
    }
}

wrap_life_span_handler! {
    struct SmokeLifeSpan { state: Arc<State> }
    impl LifeSpanHandler {
        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            self.state.closed.store(true, Ordering::Relaxed);
        }
    }
}

pub fn dispatch() -> Option<ExitCode> {
    let args = args::Args::new();
    api_hash(sys::CEF_API_VERSION_LAST, 0);
    let state = Arc::new(State::default());
    let mut app = SmokeApp::new(state.clone());
    // CEF children reuse this executable. They must not parse Ramify flags or start GPUI.
    let code = execute_process(Some(args.as_main_args()), Some(&mut app), null_mut());
    if code >= 0 {
        return Some(ExitCode::from(u8::try_from(code).unwrap_or(1)));
    }

    env::args_os()
        .skip(1)
        .any(|arg| arg == "--cef-smoke")
        .then(|| match run(&args, app, state) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("CEF smoke failed: {error}");
                ExitCode::FAILURE
            }
        })
}

fn directory(variable: &str) -> Result<PathBuf, String> {
    let path = env::var_os(variable).ok_or_else(|| format!("{variable} is required"))?;
    let path = fs::canonicalize(&path)
        .map_err(|error| format!("{variable} ({}): {error}", Path::new(&path).display()))?;
    if !path.is_dir() {
        return Err(format!("{variable} is not a directory: {}", path.display()));
    }
    Ok(path)
}

fn cef_path(path: &Path) -> Result<CefString, String> {
    path.to_str()
        .map(CefString::from)
        .ok_or_else(|| format!("non-UTF-8 CEF path: {}", path.display()))
}

fn settings(external_pump: bool) -> Result<Settings, String> {
    let resources = directory("CEF_PATH")?;
    let profile = directory("RAMIFY_CEF_PROFILE")?;
    if fs::read_dir(&profile)
        .map_err(|error| error.to_string())?
        .next()
        .is_some()
    {
        return Err("RAMIFY_CEF_PROFILE must be a fresh, empty directory".into());
    }
    for file in [
        "libcef.so",
        "icudtl.dat",
        "resources.pak",
        "chrome_100_percent.pak",
        "chrome_200_percent.pak",
        "v8_context_snapshot.bin",
        "locales/en-US.pak",
    ] {
        if !resources.join(file).is_file() {
            return Err(format!(
                "missing CEF resource: {}",
                resources.join(file).display()
            ));
        }
    }
    Ok(Settings {
        no_sandbox: 0,
        // Use the main executable's path as CEF's default Linux subprocess path.
        command_line_args_disabled: 1,
        windowless_rendering_enabled: 1,
        external_message_pump: i32::from(external_pump),
        root_cache_path: cef_path(&profile)?,
        log_file: cef_path(&profile.join("debug.log"))?,
        resources_dir_path: cef_path(&resources)?,
        locales_dir_path: cef_path(&resources.join("locales"))?,
        locale: CefString::from("en-US"),
        ..Default::default()
    })
}

fn run(args: &args::Args, app: App, state: Arc<State>) -> Result<(), String> {
    let settings = settings(false)?;
    eprintln!(
        "CEF smoke starting: pid={}, subprocess={}",
        std::process::id(),
        env::current_exe()
            .map_err(|error| error.to_string())?
            .display()
    );
    initialize_cef(args, &settings, app)?;
    let result = run_browser(state);
    shutdown();
    eprintln!("CEF shutdown complete");
    result
}

fn initialize_cef(args: &args::Args, settings: &Settings, mut app: App) -> Result<(), String> {
    if initialize(
        Some(args.as_main_args()),
        Some(settings),
        Some(&mut app),
        null_mut(),
    ) == 0
    {
        return Err(format!(
            "cef_initialize returned 0 (CEF exit code {})",
            get_exit_code()
        ));
    }
    eprintln!("CEF initialized");
    Ok(())
}

fn run_browser(state: Arc<State>) -> Result<(), String> {
    if !pump_until(Duration::from_secs(5), || {
        state.ready.load(Ordering::Relaxed)
    }) {
        return Err("no CEF context-initialized callback".into());
    }
    let window = WindowInfo::default().set_as_windowless(0);
    let mut client = SmokeClient::new(state.clone());
    let browser = browser_host_create_browser_sync(
        Some(&window),
        Some(&mut client),
        Some(&CefString::from(PAGE)),
        Some(&BrowserSettings::default()),
        None,
        None,
    )
    .ok_or("CEF could not create the OSR browser")?;

    let painted = pump_until(Duration::from_secs(10), || {
        state.painted.load(Ordering::Relaxed)
    });
    if painted {
        // Keep the live renderer observable for the /proc isolation check.
        pump_until(Duration::from_secs(2), || false);
    }
    browser.host().expect("CEF browser host").close_browser(1);
    drop(browser);
    if !pump_until(Duration::from_secs(5), || {
        state.closed.load(Ordering::Relaxed)
    }) {
        eprintln!("CEF close callback missing; waiting for the outer smoke timeout");
        // Calling shutdown with a live browser is invalid.
        loop {
            do_message_loop_work();
            thread::sleep(Duration::from_millis(10));
        }
    }
    eprintln!("CEF browser closed");
    if painted {
        Ok(())
    } else {
        Err("no diagnostic OSR frame received".into())
    }
}

fn pump_until(duration: Duration, ready: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + duration;
    while !ready() && Instant::now() < deadline {
        do_message_loop_work();
        thread::sleep(Duration::from_millis(10));
    }
    ready()
}

pub(crate) const MAX_PUMP_INTERVAL: Duration = Duration::from_millis(30);

/// CEF can call from any thread, including from inside do_message_loop_work.
/// Only the GPUI foreground future consumes requests and calls CEF.
#[derive(Default)]
pub(crate) struct PumpSchedule(Mutex<PumpRequest>);

#[derive(Default)]
struct PumpRequest {
    deadline: Option<Instant>,
    waker: Option<Waker>,
}

impl PumpSchedule {
    fn request(&self, delay_ms: i64) {
        let delay = Duration::from_millis(delay_ms.max(0) as u64).min(MAX_PUMP_INTERVAL);
        let waker = {
            let mut request = self.0.lock().unwrap();
            request.deadline = Some(Instant::now() + delay);
            request.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Returns None when work is due, consuming the request *before* pumping.
    pub fn wait_until(
        &self,
        fallback: Instant,
        not_before: Instant,
        waker: &Waker,
    ) -> Option<Instant> {
        let mut request = self.0.lock().unwrap();
        let deadline = request
            .deadline
            .unwrap_or(fallback)
            .min(fallback)
            .max(not_before);
        if deadline <= Instant::now() {
            request.deadline = None;
            request.waker = None;
            None
        } else {
            request.waker = Some(waker.clone());
            Some(deadline)
        }
    }

    fn clear(&self) {
        self.0.lock().unwrap().waker = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Viewport {
    pub width: i32,
    pub height: i32,
    pub scale: f32,
}

impl Viewport {
    fn rect(self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Frames {
    pub revision: u64,
    pub view: Option<Arc<RenderImage>>,
    pub popup: Option<(Rect, Arc<RenderImage>)>,
    pub loaded: bool,
    pub scroll_y: f64,
    pub probe: Option<(i32, i32)>,
    pub fixture_ticks: Option<u32>,
}

struct Surface {
    viewport: Viewport,
    popup_visible: bool,
    popup_rect: Option<Rect>,
    frames: Frames,
    closing: bool,
    closed: bool,
    drag: DragGate<DragOperationsMask>,
    drag_moves: VecDeque<(i32, i32)>,
    last_view_pointer: (i32, i32),
}

impl Surface {
    fn changed(&mut self) {
        self.frames.revision = self.frames.revision.wrapping_add(1);
    }

    fn clear_popup(&mut self) {
        self.frames.popup = None;
        self.changed();
    }
}

type SurfaceRef = Arc<Mutex<Surface>>;

struct Live {
    browser: Browser,
    surface: SurfaceRef,
}

/// Main-thread only: all CEF entry points from GPUI are called serially here.
/// CEF callbacks publish into their own generation's mailbox, never borrow GPUI.
pub(crate) struct Runtime {
    state: Arc<State>,
    fixture: Fixture,
    browsers: Registry<Live>,
    pumping: Cell<bool>,
    closing: bool,
    initialized: bool,
}

impl Runtime {
    pub fn start(fixture: Fixture, schedule: Arc<PumpSchedule>) -> Result<Self, String> {
        let settings = settings(true)?;
        let state = Arc::new(State {
            schedule: Some(schedule),
            ..Default::default()
        });
        eprintln!("CEF integrated starting: pid={}", std::process::id());
        initialize_cef(&args::Args::new(), &settings, SmokeApp::new(state.clone()))?;
        Ok(Self {
            state,
            fixture,
            browsers: Registry::default(),
            pumping: Cell::new(false),
            closing: false,
            initialized: true,
        })
    }

    pub fn ready(&self) -> bool {
        self.state.ready.load(Ordering::Relaxed)
    }

    pub fn pump(&mut self) {
        if !self.initialized || self.pumping.replace(true) {
            return;
        }
        do_message_loop_work();
        self.pumping.set(false);
        self.browsers
            .reap(|entry| entry.surface.lock().unwrap().closed);
    }

    pub fn open(
        &mut self,
        node: NodeId,
        url: &str,
        viewport: Viewport,
    ) -> Result<Instance, &'static str> {
        if self.closing || !self.initialized || !self.ready() || !self.fixture.allows(url) {
            return Err("browser creation unavailable or outside the fixture origin");
        }
        let fixture = self.fixture;
        self.browsers.insert(node, || {
            let surface = Arc::new(Mutex::new(Surface {
                viewport,
                popup_visible: false,
                popup_rect: None,
                frames: Frames::default(),
                closing: false,
                closed: false,
                drag: DragGate::default(),
                drag_moves: VecDeque::new(),
                last_view_pointer: (0, 0),
            }));
            let mut context = request_context_create_context(
                Some(&RequestContextSettings::default()),
                Some(&mut LocalContext::new(fixture)),
            )
            .ok_or("could not create fixture request context")?;
            let mut window = WindowInfo::default().set_as_windowless(0);
            window.runtime_style = RuntimeStyle::ALLOY;
            let browser = browser_host_create_browser_sync(
                Some(&window),
                Some(&mut CardClient::new(surface.clone(), fixture)),
                Some(&CefString::from(url)),
                Some(&BrowserSettings::default()),
                None,
                Some(&mut context),
            )
            .ok_or("could not create CEF OSR browser")?;
            Ok(Live { browser, surface })
        })
    }

    pub fn host(&self, id: Instance) -> Option<BrowserHost> {
        let entry = self.browsers.get(id)?;
        if entry.surface.lock().unwrap().closing {
            return None;
        }
        entry.browser.host()
    }

    pub fn frames(&self, id: Instance) -> Option<Frames> {
        let entry = self.browsers.get(id)?;
        let surface = entry.surface.lock().unwrap();
        (!surface.closing).then(|| surface.frames.clone())
    }

    pub fn arm_drag(&self, id: Instance, position: (i32, i32)) {
        if let Some(entry) = self.browsers.get(id) {
            let mut surface = entry.surface.lock().unwrap();
            if !surface.closing {
                surface.last_view_pointer = position;
                let point = virtual_screen(position, surface.viewport.scale);
                if surface.drag_moves.len() == 32 {
                    surface.drag_moves.pop_front();
                }
                surface.drag_moves.push_back(point);
                surface.drag.arm();
            }
        }
    }

    pub fn take_drag(&self, id: Instance) -> Option<String> {
        self.browsers
            .get(id)?
            .surface
            .lock()
            .unwrap()
            .drag
            .take_offer()
    }

    pub fn finish_drag(&self, id: Instance, position: (i32, i32), dropped: bool) -> bool {
        self.browsers.get(id).is_some_and(|entry| {
            finish_drag(&entry.surface, Some(&entry.browser), position, dropped)
        })
    }

    // Used only by --drag-smoke to locate the fixture's real image link. The
    // script doesn't generate any input, change the destination, or start a drag.
    pub fn probe_link(&self, id: Instance) {
        let Some(entry) = self.browsers.get(id) else {
            return;
        };
        let Some(frame) = entry.browser.main_frame() else {
            return;
        };
        if CefString::from(&frame.url()).to_string() != self.fixture.start_url() {
            return;
        }
        entry.surface.lock().unwrap().frames.probe = None;
        frame.execute_java_script(
            Some(&CefString::from(
                "(() => { const i = document.querySelector('a[href=\"/target.html\"] img'); \
                 if (!i) return; i.scrollIntoView({block:'center'}); \
                 requestAnimationFrame(() => { const r = i.getBoundingClientRect(); \
                 document.title = `RamifyT5:${Math.floor(r.x + 22)}:${Math.floor(r.y + 22)}`; }); })()",
            )),
            None,
            1,
        );
    }

    pub fn probe_ticks(&self, id: Instance) {
        let Some(frame) = self
            .browsers
            .get(id)
            .and_then(|entry| entry.browser.main_frame())
        else {
            return;
        };
        if self
            .fixture
            .allows(&CefString::from(&frame.url()).to_string())
        {
            frame.execute_java_script(
                Some(&CefString::from(
                    "setInterval(() => { const ticks = document.querySelector('#ticks'); \
                     if (ticks) document.title = `RamifyTicks:${ticks.textContent}`; }, 120);",
                )),
                None,
                1,
            );
        }
    }

    pub fn resize(&self, id: Instance, viewport: Viewport) {
        let Some(host) = self.host(id) else { return };
        let entry = self.browsers.get(id).unwrap();
        let previous = {
            let mut surface = entry.surface.lock().unwrap();
            if surface.viewport == viewport {
                return;
            }
            let previous = std::mem::replace(&mut surface.viewport, viewport);
            surface.frames.view = None;
            surface.clear_popup();
            previous
        };
        if viewport.scale != previous.scale {
            host.notify_screen_info_changed();
        }
        host.was_resized();
    }

    pub fn close_all(&mut self) {
        self.closing = true;
        for entry in self.browsers.values() {
            close_entry(entry);
        }
    }

    pub fn close(&self, id: Instance) {
        if let Some(entry) = self.browsers.get(id) {
            close_entry(entry);
        }
    }

    pub fn finish_close(&mut self) -> bool {
        if !self.closing || !self.browsers.is_empty() {
            return false;
        }
        if self.initialized {
            self.initialized = false;
            shutdown();
            self.state.schedule.as_ref().unwrap().clear();
            eprintln!("CEF integrated shutdown complete");
        }
        true
    }
}

fn close_entry(entry: &Live) {
    let position = {
        let mut surface = entry.surface.lock().unwrap();
        if surface.closing {
            return;
        }
        surface.closing = true;
        surface.frames = Frames::default();
        surface.last_view_pointer
    };
    finish_drag(&entry.surface, Some(&entry.browser), position, false);
    if let Some(host) = entry.browser.host() {
        host.close_browser(1);
    }
}

fn finish_drag(
    surface: &SurfaceRef,
    browser: Option<&Browser>,
    (x, y): (i32, i32),
    dropped: bool,
) -> bool {
    let operation = {
        let mut surface = surface.lock().unwrap();
        surface.drag_moves.clear();
        surface.drag.finish()
    };
    let Some(operation) = operation else {
        return false;
    };
    if let Some(host) = browser
        .filter(|browser| browser.is_valid() != 0)
        .and_then(ImplBrowser::host)
    {
        host.drag_source_ended_at(
            x,
            y,
            if dropped {
                operation
            } else {
                Default::default()
            },
        );
        host.drag_source_system_drag_ended();
        eprintln!("CEF drag completed: dropped={dropped}, source-view=({x},{y})");
    }
    true
}

fn virtual_screen((x, y): (i32, i32), scale: f32) -> (i32, i32) {
    (
        (x as f32 * scale).round() as i32,
        (y as f32 * scale).round() as i32,
    )
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if self.initialized {
            // Fallback if the platform exits its loop without the close callback.
            self.close_all();
            while !self.finish_close() {
                self.pump();
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

wrap_client! {
    struct CardClient { surface: SurfaceRef, fixture: Fixture }
    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(CardRender::new(self.surface.clone(), self.fixture))
        }
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(CardDisplay::new(self.surface.clone()))
        }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(CardLife::new(self.surface.clone()))
        }
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(CardLoad::new(self.surface.clone(), self.fixture))
        }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(LocalNavigation::new(self.fixture))
        }
        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(DenyPermissions::new())
        }
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(NoContextMenu::new())
        }
        fn dialog_handler(&self) -> Option<DialogHandler> {
            Some(NoFileDialog::new())
        }
        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(NoDownload::new())
        }
    }
}

wrap_render_handler! {
    struct CardRender { surface: SurfaceRef, fixture: Fixture }
    impl RenderHandler {
        fn start_dragging(
            &self, _browser: Option<&mut Browser>, data: Option<&mut DragData>,
            allowed_ops: DragOperationsMask, screen_x: i32, screen_y: i32,
        ) -> i32 {
            // CEF gives the anchor URL separately from dragged image/file data.
            // Don't fall back to a fragment URL, filename, or image bytes.
            let Some(data) = data.filter(|data| data.is_link() != 0) else { return 0 };
            let url = CefString::from(&data.link_url()).to_string();
            use sys::cef_drag_operations_mask_t as Mask;
            let allowed = allowed_ops.as_ref().0;
            let Some(operation) = [Mask::DRAG_OPERATION_LINK, Mask::DRAG_OPERATION_COPY]
                .into_iter().find(|op| allowed & op.0 != 0) else { return 0 };
            let mut surface = self.surface.lock().unwrap();
            // Correlate with motion delivered during this press, in the same
            // virtual physical-screen space returned by GetScreenPoint.
            if surface.closing || !surface.drag_moves.iter().any(|&(x,y)| {
                x.abs_diff(screen_x) <= 1 && y.abs_diff(screen_y) <= 1
            }) || !self.fixture.allows(&url) || !surface.drag.accept(url, operation.into()) {
                return 0;
            }
            // StartDragging reports screen coordinates. The board uses its own
            // pointer stream; it never reinterprets these as view coordinates.
            eprintln!("CEF StartDragging accepted: screen=({screen_x},{screen_y})");
            1
        }

        fn on_scroll_offset_changed(&self, _browser: Option<&mut Browser>, _x: f64, y: f64) {
            self.surface.lock().unwrap().frames.scroll_y = y;
        }

        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                *rect = self.surface.lock().unwrap().viewport.rect();
            }
        }

        fn screen_info(&self, _browser: Option<&mut Browser>, info: Option<&mut ScreenInfo>) -> i32 {
            let Some(info) = info else { return 0 };
            let viewport = self.surface.lock().unwrap().viewport;
            *info = ScreenInfo {
                device_scale_factor: viewport.scale,
                depth: 24,
                depth_per_component: 8,
                rect: viewport.rect(),
                available_rect: viewport.rect(),
                ..Default::default()
            };
            1
        }

        fn screen_point(
            &self, _browser: Option<&mut Browser>, x: i32, y: i32,
            screen_x: Option<&mut i32>, screen_y: Option<&mut i32>,
        ) -> i32 {
            let (Some(screen_x), Some(screen_y)) = (screen_x, screen_y) else { return 0 };
            // Model a virtual screen local to this OSR view. This is used to
            // position Chromium widgets, not to move the compositor pointer.
            let scale = self.surface.lock().unwrap().viewport.scale;
            (*screen_x, *screen_y) = virtual_screen((x, y), scale);
            1
        }

        fn on_popup_show(&self, _browser: Option<&mut Browser>, show: i32) {
            let mut surface = self.surface.lock().unwrap();
            surface.popup_visible = show != 0;
            if show == 0 {
                surface.popup_rect = None;
                surface.clear_popup();
            }
        }

        fn on_popup_size(&self, _browser: Option<&mut Browser>, rect: Option<&Rect>) {
            let mut surface = self.surface.lock().unwrap();
            surface.popup_rect = rect.cloned();
            surface.clear_popup();
        }

        fn on_paint(
            &self, _browser: Option<&mut Browser>, kind: PaintElementType, _dirty: Option<&[Rect]>,
            buffer: *const u8, width: i32, height: i32,
        ) {
            let mut surface = self.surface.lock().unwrap();
            let popup = match kind {
                PaintElementType::VIEW => None,
                PaintElementType::POPUP if surface.popup_visible => {
                    let Some(rect) = surface.popup_rect.clone() else { return };
                    Some(rect)
                }
                _ => return,
            };
            let viewport = surface.viewport;
            let expected = popup.clone().unwrap_or_else(|| viewport.rect());
            if surface.closing || buffer.is_null()
                || !matching_pixels(width, expected.width, viewport.scale)
                || !matching_pixels(height, expected.height, viewport.scale)
            {
                return;
            }
            let len = width as usize * height as usize * 4;
            // SAFETY: CEF documents width*height*4 BGRA bytes valid for the
            // duration of OnPaint. Copy the full buffer; never retain its pointer.
            let bytes = unsafe { std::slice::from_raw_parts(buffer, len) }.to_vec();
            let buffer = image::RgbaImage::from_raw(width as u32, height as u32, bytes).unwrap();
            // GPUI RenderImage consumes BGRA, despite the image crate's storage type.
            let image = Arc::new(RenderImage::new([image::Frame::new(buffer)]));
            if let Some(rect) = popup {
                surface.frames.popup = Some((rect, image));
            } else {
                surface.frames.view = Some(image);
            }
            surface.changed();
        }
    }
}

wrap_display_handler! {
    struct CardDisplay { surface: SurfaceRef }
    impl DisplayHandler {
        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let Some(title) = title else { return };
            let title = title.to_string();
            if let Some(ticks) = title.strip_prefix("RamifyTicks:").and_then(|n| n.parse().ok()) {
                self.surface.lock().unwrap().frames.fixture_ticks = Some(ticks);
                return;
            }
            let Some((x, y)) = title.strip_prefix("RamifyT5:").and_then(|p| p.split_once(':')) else {
                return;
            };
            if let (Ok(x), Ok(y)) = (x.parse(), y.parse()) {
                self.surface.lock().unwrap().frames.probe = Some((x, y));
            }
        }
    }
}

fn matching_pixels(pixels: i32, dips: i32, scale: f32) -> bool {
    // Fractional DIP edges can be rounded independently by Chromium.
    (1..=4096).contains(&pixels) && dips > 0 && (pixels as f32 - dips as f32 * scale).abs() < 1.01
}

wrap_life_span_handler! {
    struct CardLife { surface: SurfaceRef }
    impl LifeSpanHandler {
        fn on_before_popup(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _popup_id: i32,
            _url: Option<&CefString>, _target_frame: Option<&CefString>, _disposition: WindowOpenDisposition,
            _gesture: i32, _features: Option<&PopupFeatures>, _window: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>, _settings: Option<&mut BrowserSettings>,
            _extra: Option<&mut Option<DictionaryValue>>, _no_js: Option<&mut i32>,
        ) -> i32 { 1 }

        fn do_close(&self, browser: Option<&mut Browser>) -> i32 {
            // Pinned Alloy OSR contract: returning false destroys the browser.
            // Finish while the host is still valid, not from OnBeforeClose.
            let position = {
                let mut surface = self.surface.lock().unwrap();
                surface.closing = true;
                surface.last_view_pointer
            };
            finish_drag(&self.surface, browser.as_deref(), position, false);
            0
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            let mut surface = self.surface.lock().unwrap();
            surface.closing = true;
            surface.closed = true;
            surface.frames = Frames::default();
            // If CEF skipped DoClose during teardown, only discard local state.
            surface.drag = DragGate::default();
            surface.drag_moves.clear();
            eprintln!("CEF integrated OnBeforeClose");
        }
    }
}

wrap_load_handler! {
    struct CardLoad { surface: SurfaceRef, fixture: Fixture }
    impl LoadHandler {
        fn on_load_end(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, status: i32) {
            if (200..300).contains(&status) && frame.is_some_and(|frame| {
                frame.is_main() != 0 && self.fixture.allows(&CefString::from(&frame.url()).to_string())
            }) {
                let mut surface = self.surface.lock().unwrap();
                if !surface.closing {
                    surface.frames.loaded = true;
                    surface.changed();
                    eprintln!("CEF fixture main document loaded: HTTP {status}");
                }
            }
        }
    }
}

wrap_request_handler! {
    struct LocalNavigation { fixture: Fixture }
    impl RequestHandler {
        fn on_before_browse(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, request: Option<&mut Request>,
            _gesture: i32, _redirect: i32,
        ) -> i32 {
            i32::from(!allowed_request(self.fixture, request))
        }

        fn on_open_urlfrom_tab(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, url: Option<&CefString>,
            disposition: WindowOpenDisposition, _gesture: i32,
        ) -> i32 {
            i32::from(disposition != WindowOpenDisposition::CURRENT_TAB
                || !url.is_some_and(|url| self.fixture.allows(&url.to_string())))
        }
    }
}

wrap_request_context_handler! {
    struct LocalContext { fixture: Fixture }
    impl RequestContextHandler {
        fn resource_request_handler(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _request: Option<&mut Request>,
            _navigation: i32, is_download: i32, _initiator: Option<&CefString>, disable_default: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            if is_download != 0 && let Some(disable_default) = disable_default {
                *disable_default = 1;
            }
            Some(LocalResource::new(self.fixture))
        }
    }
}

fn allowed_request(fixture: Fixture, request: Option<&mut Request>) -> bool {
    request.is_some_and(|request| fixture.allows(&CefString::from(&request.url()).to_string()))
}

wrap_resource_request_handler! {
    struct LocalResource { fixture: Fixture }
    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            if allowed_request(self.fixture, request) {
                ReturnValue::CONTINUE
            } else {
                ReturnValue::CANCEL
            }
        }

        fn on_resource_redirect(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _request: Option<&mut Request>,
            _response: Option<&mut Response>, target: Option<&mut CefString>,
        ) {
            if let Some(target) = target && !self.fixture.allows(&target.to_string()) {
                // The redirect hook cannot cancel directly. Never follow the remote URL.
                if !target.try_set("about:blank") {
                    eprintln!("CEF fixture: could not rewrite a disallowed redirect");
                }
            }
        }
    }
}

wrap_permission_handler! {
    struct DenyPermissions;
    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _origin: Option<&CefString>,
            _permissions: u32, callback: Option<&mut MediaAccessCallback>,
        ) -> i32 {
            if let Some(callback) = callback { callback.cancel(); }
            1
        }
        fn on_show_permission_prompt(
            &self, _browser: Option<&mut Browser>, _prompt: u64, _origin: Option<&CefString>, _permissions: u32,
            callback: Option<&mut PermissionPromptCallback>,
        ) -> i32 {
            if let Some(callback) = callback { callback.cont(PermissionRequestResult::DENY); }
            1
        }
    }
}

wrap_context_menu_handler! {
    struct NoContextMenu;
    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
        ) {
            if let Some(model) = model { model.clear(); }
        }
    }
}

wrap_dialog_handler! {
    struct NoFileDialog;
    impl DialogHandler {
        fn on_file_dialog(
            &self, _browser: Option<&mut Browser>, _mode: FileDialogMode, _title: Option<&CefString>,
            _path: Option<&CefString>, _filters: Option<&mut CefStringList>, _extensions: Option<&mut CefStringList>,
            _descriptions: Option<&mut CefStringList>, callback: Option<&mut FileDialogCallback>,
        ) -> i32 {
            if let Some(callback) = callback { callback.cancel(); }
            1
        }
    }
}

wrap_download_handler! {
    struct NoDownload;
    impl DownloadHandler {
        fn can_download(
            &self, _browser: Option<&mut Browser>, _url: Option<&CefString>, _method: Option<&CefString>,
        ) -> i32 { 0 }

        fn on_before_download(
            &self, _browser: Option<&mut Browser>, _item: Option<&mut DownloadItem>, _name: Option<&CefString>,
            _callback: Option<&mut BeforeDownloadCallback>,
        ) -> i32 { 1 } // Never call Continue.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::Wake;

    #[test]
    fn schedule_is_wakeable_and_has_a_bounded_fallback() {
        #[derive(Default)]
        struct WakeFlag(AtomicBool);
        impl Wake for WakeFlag {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let wake = Arc::new(WakeFlag::default());
        let waker = Waker::from(wake.clone());
        let schedule = Arc::new(PumpSchedule::default());
        let now = Instant::now();
        let fallback = now + Duration::from_secs(5);
        assert_eq!(schedule.wait_until(fallback, now, &waker), Some(fallback));
        let worker = schedule.clone();
        thread::spawn(move || worker.request(0)).join().unwrap();
        assert!(wake.0.load(Ordering::Relaxed));
        let minimum = Instant::now() + Duration::from_secs(1);
        assert_eq!(
            schedule.wait_until(fallback, minimum, &waker),
            Some(minimum)
        );
        assert_eq!(schedule.wait_until(fallback, now, &waker), None);
        schedule.request(i64::MAX);
        assert!(schedule.0.lock().unwrap().deadline.unwrap() <= Instant::now() + MAX_PUMP_INTERVAL);
        assert_eq!(schedule.wait_until(Instant::now(), now, &waker), None);
        assert_eq!(schedule.wait_until(fallback, now, &waker), Some(fallback));
    }

    #[test]
    fn frame_dimensions_use_device_scale_not_camera_zoom() {
        assert!(matching_pixels(951, 761, 1.25));
        assert!(matching_pixels(952, 761, 1.25));
        assert!(matching_pixels(1522, 761, 2.));
        assert!(!matching_pixels(761, 761, 2.));
        assert!(!matching_pixels(i32::MAX, 761, 2.));
    }
}
