mod app;
mod backend;
mod settings;
mod ui;
mod workspace;

use gpui_kit::*;

// The `actions!` macro derives `PartialEq` only.
#[allow(clippy::derive_partial_eq_without_eq)]
mod actions {
    gpui_kit::actions!(orlens, [Quit, About]);
}
use actions::{About, Quit};

fn main() {
    // Bundled icon set (window controls, UI icons) used by gpui-component,
    // plus orlens's own extras.
    gpui_kit::application()
        .with_assets(ui::icons::AppAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            settings::AppSettings::init(cx);
            let user_settings = settings::AppSettings::get(cx).clone();
            ui::keymap::init(&user_settings, cx);
            ui::fonts::load(cx);
            ui::theme::init(cx);
            backend::Backend::init(cx);
            ui::resource_table::delegate::init(cx);
            ui::terminal::init(cx);

            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.on_action(|_: &About, _cx| {});
            cx.bind_keys([
                KeyBinding::new("cmd-q", Quit, None),
                KeyBinding::new("ctrl-q", Quit, None),
            ]);
            cx.set_menus(vec![Menu {
                name: "orlens".into(),
                disabled: false,
                items: vec![
                    MenuItem::action("About orlens", About),
                    MenuItem::separator(),
                    MenuItem::action("Quit", Quit),
                ],
            }]);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let min_size = size(px(900.), px(600.));
            let window_bounds = settings::AppSettings::get(cx)
                .layout
                .window
                .and_then(|g| g.to_bounds(min_size))
                .unwrap_or_else(|| {
                    WindowBounds::Windowed(Bounds::centered(None, size(px(1400.), px(900.)), cx))
                });
            let options = WindowOptions {
                window_bounds: Some(window_bounds),
                // Prefer the native frame. Compositors without server-side decorations
                // (e.g. GNOME on Wayland) fall back to client-side, where `AppShell`
                // renders a gpui-component `TitleBar`; the transparent background lets
                // `Root`'s window border draw its shadow and rounded corners.
                window_decorations: Some(WindowDecorations::Server),
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                window_background: WindowBackgroundAppearance::Transparent,
                app_id: Some("orlens".into()),
                window_min_size: Some(min_size),
                titlebar: Some(TitlebarOptions {
                    title: Some("orlens".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| workspace::Workspace::new(window, cx))
            })
            .expect("failed to open main window");
            cx.activate(true);
        });
}
