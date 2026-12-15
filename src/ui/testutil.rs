//! Headless UI test setup: the app's globals without a real window, against
//! the shared k3s cluster (see `backend::testutil`).

// Test-only helpers: gpui test futures hold non-`Send` handles.
#![allow(
    clippy::future_not_send,
    clippy::default_trait_access,
    clippy::large_futures,
    clippy::doc_markdown,
    clippy::needless_pass_by_ref_mut
)]

use std::path::PathBuf;

use gpui_kit::*;

use crate::backend::{self, Backend, ClientPool};
use crate::settings::AppSettings;
use crate::ui;

/// A fresh, empty settings folder for one test.
pub fn settings_dir(name: &str) -> PathBuf {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/ui-test")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("settings dir");
    dir
}

/// Install what `main` installs, with `pool` as the backend's clusters and
/// `dir` as the (private) settings folder.
pub fn init(cx: &mut App, pool: ClientPool, dir: PathBuf) {
    gpui_kit::init(cx);
    cx.set_global(AppSettings::load(Some(dir)));
    let settings = AppSettings::get(cx).clone();
    ui::keymap::init(&settings, cx);
    ui::theme::init(cx);
    Backend::init_with(pool, cx);
    ui::resource_table::delegate::init(cx);
    ui::terminal::init(cx);
    let _ = backend::Backend::global(cx);
}

/// Open the app window as the app does (inside gpui-kit's `Root`, which
/// dialogs and notifications need) and return its first pane.
pub fn open_app(
    cx: &mut gpui::TestAppContext,
) -> (
    gpui::WindowHandle<gpui_kit::base::Root>,
    gpui::Entity<crate::app::AppShell>,
) {
    let (window, workspace) = open_workspace(cx);
    let shell = cx.read(|cx| workspace.read(cx).panes()[0].clone());
    (window, shell)
}

/// Open the app window as the app does and return its root, which holds
/// the panes.
pub fn open_workspace(
    cx: &mut gpui::TestAppContext,
) -> (
    gpui::WindowHandle<gpui_kit::base::Root>,
    gpui::Entity<crate::workspace::Workspace>,
) {
    cx.update(|cx| {
        let (window, workspace) = gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1400.), px(900.)),
                    cx,
                ))),
                ..Default::default()
            },
            cx,
            |window, cx| cx.new(|cx| crate::workspace::Workspace::new(window, cx)),
        )
        .expect("open test window");
        (
            window.downcast::<gpui_kit::base::Root>().expect("Root"),
            workspace,
        )
    })
}

/// Give the backend's tokio thread and the app's tasks `ms` to run.
pub async fn settle(cx: &mut gpui::VisualTestContext, ms: u64) {
    for _ in 0..(ms / 50) {
        cx.background_executor
            .timer(std::time::Duration::from_millis(50))
            .await;
        cx.run_until_parked();
    }
}

/// The app window against the shared cluster with context picked, pod
/// `pod` (created here, running `script`) listed on the Pods page, and its
/// details drawer open.
pub async fn shell_on_pod(
    cx: &mut gpui::TestAppContext,
    name: &str,
    pod: &str,
    script: &str,
) -> Option<(
    gpui::VisualTestContext,
    gpui::Entity<crate::app::AppShell>,
    crate::backend::store::Uid,
)> {
    shell_on_pod_with(cx, name, pod, script, Vec::new()).await
}

/// [`shell_on_pod`] with `extra` kubeconfigs loaded besides the cluster's.
pub async fn shell_on_pod_with(
    cx: &mut gpui::TestAppContext,
    name: &str,
    pod: &str,
    script: &str,
    extra: Vec<crate::backend::kubeconfig::Source>,
) -> Option<(
    gpui::VisualTestContext,
    gpui::Entity<crate::app::AppShell>,
    crate::backend::store::Uid,
)> {
    use crate::backend::testutil as cluster;
    let pool = cluster::pool_blocking()?;
    let client = cluster::block_on(pool.client(Some(cluster::CONTEXT))).unwrap();
    cluster::block_on(cluster::run_pod(&client, pod, 9, script));
    if !extra.is_empty() {
        cluster::block_on(pool.add_sources(extra)).expect("extra kubeconfigs");
    }
    cx.executor().allow_parking();
    cx.update(|cx| init(cx, pool, settings_dir(name)));
    let (window, app) = open_app(cx);
    let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
    settle(&mut vcx, 1500).await;
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.pick_context(cluster::CONTEXT.into(), window, cx);
    });
    settle(&mut vcx, 2000).await;
    let mut uid = None;
    for _ in 0..60 {
        uid = app.update_in(&mut vcx, |shell, _, cx| {
            shell.view.find_uid("default", pod, cx)
        });
        if uid.is_some() {
            break;
        }
        settle(&mut vcx, 500).await;
    }
    let uid = uid.unwrap_or_else(|| panic!("pod {pod} listed"));
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.open_drawer(uid.clone(), window, cx);
    });
    settle(&mut vcx, 2000).await;
    Some((vcx, app, uid))
}
