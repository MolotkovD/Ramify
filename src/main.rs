#[cfg(all(feature = "browser", target_os = "linux"))]
mod browser;
#[cfg(all(feature = "browser", target_os = "linux"))]
mod cef_adapter;
#[cfg(all(feature = "browser", target_os = "linux"))]
mod ui;

fn main() -> std::process::ExitCode {
    #[cfg(all(feature = "browser", target_os = "linux"))]
    if let Some(code) = cef_adapter::dispatch() {
        return code;
    }

    #[cfg(all(feature = "browser", target_os = "linux"))]
    if !std::env::args_os().skip(1).any(|arg| arg == "--gpui-smoke") {
        return ui::run();
    }

    #[cfg(feature = "gui")]
    gui::run(std::env::args_os().skip(1).any(|arg| arg == "--gpui-smoke"));
    #[cfg(not(feature = "gui"))]
    println!("Hello, world!");

    std::process::ExitCode::SUCCESS
}

#[cfg(feature = "gui")]
mod gui {
    use std::time::Duration;

    use gpui::{
        App, AppContext, Bounds, Context, IntoElement, ParentElement, QuitMode, Render, Styled,
        TitlebarOptions, Window, WindowBounds, WindowOptions, div, px, rgb, size,
    };

    struct SmokeWindow;

    impl Render for SmokeWindow {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(0x20242a))
                .text_color(rgb(0xffffff))
                .child("Ramify — GPUI smoke test")
        }
    }

    pub fn run(smoke: bool) {
        gpui_platform::application()
            .with_quit_mode(QuitMode::LastWindowClosed)
            .run(move |cx: &mut App| {
                #[cfg(target_os = "linux")]
                if smoke {
                    let backend = cx.compositor_name();
                    assert!(
                        matches!(backend, "Wayland" | "X11"),
                        "GPUI smoke test requires a graphical backend; got {backend}"
                    );
                }

                let bounds = Bounds::centered(None, size(px(480.), px(240.)), cx);
                let window = cx.open_window(
                    WindowOptions {
                        titlebar: Some(TitlebarOptions {
                            title: Some("Ramify GPUI smoke".into()),
                            ..Default::default()
                        }),
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    |_, cx| cx.new(|_| SmokeWindow),
                );
                cx.spawn(async move |cx| {
                    window.await.expect("failed to open the Ramify GPUI window");
                    cx.update(|cx| {
                        cx.activate(true);
                        #[cfg(target_os = "linux")]
                        eprintln!("GPUI window opened: backend={}", cx.compositor_name());
                    });

                    if smoke {
                        cx.background_executor().timer(Duration::from_secs(3)).await;
                        eprintln!("GPUI smoke timer elapsed; quitting");
                        cx.update(|cx| cx.quit());
                    }
                })
                .detach();
            });
    }
}
