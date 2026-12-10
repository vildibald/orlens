//! End-to-end UI scenarios against the shared k3s cluster: logins that
//! wait for the user, draining a node, node and local shells, and the
//! mouse driving the whole window.
//!
//! Each `#[gpui::test]` only calls a plain async fn: the macro overflows
//! rustc's stack expanding long bodies.
#![allow(
    clippy::future_not_send,
    clippy::too_many_lines,
    clippy::semicolon_if_nothing_returned,
    clippy::cast_precision_loss,
    clippy::while_float,
    clippy::suboptimal_flops,
    clippy::needless_pass_by_ref_mut
)]

use std::time::Duration;

use gpui::{
    Entity, Modifiers, MouseButton, Pixels, ScrollDelta, ScrollEvent, TestAppContext,
    VisualTestContext, point, px,
};
use k8s_openapi::api::core::v1::Node;

use crate::app::{AppShell, ConnState};
use crate::backend::kubeconfig::Source;
use crate::backend::testutil as cluster;
use crate::backend::trust::TrustScope;
use crate::ui::keymap::ToggleReadOnly;
use crate::ui::testutil::{settle, shell_on_pod, shell_on_pod_with};

/// An exec plugin that keeps the user waiting `secs` (printing `stderr`
/// first), then hands out a token.
fn login_plugin(name: &str, stderr: &str, secs: u32) -> String {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/ui-test")
        .join(format!("login-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("plugin");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho '{stderr}' >&2\nsleep {secs}\necho '{{\"apiVersion\":\"client.authentication.k8s.io/v1beta1\",\"kind\":\"ExecCredential\",\"status\":{{\"token\":\"t\"}}}}'\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_string_lossy().into_owned()
}

/// A kubeconfig with context `name` whose user logs in through `plugin`,
/// against a server nothing listens on.
fn login_context(name: &str, plugin: &str) -> Source {
    Source::Raw(format!(
        "apiVersion: v1
kind: Config
clusters:
- name: {name}
  cluster: {{ server: 'http://127.0.0.1:1' }}
users:
- name: {name}
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1beta1
      command: {plugin}
      interactiveMode: IfAvailable
contexts:
- name: {name}
  context: {{ cluster: {name}, user: {name} }}
"
    ))
}

fn describe(c: Option<&ConnState>) -> String {
    match c {
        None => "none".into(),
        Some(ConnState::Connecting) => "connecting".into(),
        Some(ConnState::Connected(v)) => format!("connected {v}"),
        Some(ConnState::Error(e)) => format!("error {e}"),
        Some(ConnState::WaitingForLogin(u)) => format!("waiting {u:?}"),
        Some(ConnState::NeedsTrust(r)) => format!("needs trust {}", r.run.command_line()),
    }
}

/// Wait up to 8 s for the active context to wait for a login, trusting
/// its pasted plugin when asked to.
async fn until_waiting(vcx: &mut VisualTestContext, app: &Entity<AppShell>) -> Option<ConnState> {
    for _ in 0..40 {
        let state = conn(vcx, app);
        if matches!(state, Some(ConnState::WaitingForLogin(_))) {
            return state;
        }
        if matches!(state, Some(ConnState::NeedsTrust(_))) {
            app.update_in(vcx, |shell, window, cx| {
                shell.trust_and_connect(TrustScope::Pin, window, cx);
            });
        }
        settle(vcx, 200).await;
    }
    conn(vcx, app)
}

fn conn(vcx: &mut VisualTestContext, app: &Entity<AppShell>) -> Option<ConnState> {
    app.read_with(vcx, |shell, _| shell.active_conn().cloned())
}

#[gpui::test]
async fn logins_that_wait_for_the_user(cx: &mut TestAppContext) {
    wait_for_logins(cx).await;
}

async fn wait_for_logins(cx: &mut TestAppContext) {
    let url = login_plugin(
        "url",
        "Please visit the following URL in your browser: http://127.0.0.1:8000/auth?x=1",
        10,
    );
    let plain = login_plugin("plain", "waiting for the device code", 10);
    let extra = vec![
        login_context("login-url", &url),
        login_context("login-plain", &plain),
    ];
    let Some((mut vcx, app, _)) =
        shell_on_pod_with(cx, "logins", "login-pod", "sleep 3600", extra).await
    else {
        return;
    };

    // A pasted plugin asks for trust before it runs.
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.pick_context("login-url".into(), window, cx);
    });
    for _ in 0..40 {
        if matches!(conn(&mut vcx, &app), Some(ConnState::NeedsTrust(_))) {
            break;
        }
        settle(&mut vcx, 200).await;
    }
    let state = conn(&mut vcx, &app);
    assert!(
        matches!(state, Some(ConnState::NeedsTrust(_))),
        "{}",
        describe(state.as_ref())
    );

    // Once trusted, the login page shows the URL; cancelling stops it.
    let state = until_waiting(&mut vcx, &app).await;
    assert!(
        matches!(state, Some(ConnState::WaitingForLogin(Some(_)))),
        "{}",
        describe(state.as_ref())
    );
    for nav in ["Pods", "Cluster"] {
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.select_nav(nav.into(), nav.into(), window, cx);
        });
        settle(&mut vcx, 300).await;
    }
    app.update_in(&mut vcx, |_, _, cx| {
        AppShell::cancel_login(&"login-url".into(), cx)
    });
    settle(&mut vcx, 1500).await;
    assert!(!matches!(
        conn(&mut vcx, &app),
        Some(ConnState::WaitingForLogin(_))
    ));

    // Retrying logs in again; the server then refuses the connection.
    app.update_in(&mut vcx, |shell, window, cx| shell.retry(window, cx));
    let state = until_waiting(&mut vcx, &app).await;
    assert!(
        matches!(state, Some(ConnState::WaitingForLogin(_))),
        "{}",
        describe(state.as_ref())
    );
    settle(&mut vcx, 11_000).await;
    let state = conn(&mut vcx, &app);
    assert!(
        !matches!(state, Some(ConnState::WaitingForLogin(_))),
        "{}",
        describe(state.as_ref())
    );

    // A plugin without a URL: the user finishes in a browser it opened.
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.pick_context("login-plain".into(), window, cx);
    });
    let state = until_waiting(&mut vcx, &app).await;
    assert!(
        matches!(state, Some(ConnState::WaitingForLogin(None))),
        "{}",
        describe(state.as_ref())
    );
    settle(&mut vcx, 11_000).await;
}

/// Whether `node` reaches the cordoned state `on` within 60 s.
async fn until_cordoned(
    vcx: &mut VisualTestContext,
    nodes: &kube::Api<Node>,
    node: &str,
    on: bool,
) -> bool {
    for _ in 0..120 {
        let n = cluster::block_on(nodes.get(node)).unwrap();
        if (n.spec.and_then(|s| s.unschedulable) == Some(true)) == on {
            return true;
        }
        settle(vcx, 500).await;
    }
    false
}

#[gpui::test]
async fn drain_node_shell_and_local_terminal(cx: &mut TestAppContext) {
    drain_and_shells(cx).await;
}

async fn drain_and_shells(cx: &mut TestAppContext) {
    // A pod no controller manages: the drain refuses without Force, so
    // nothing on the shared node is evicted.
    let Some((mut vcx, app, _)) = shell_on_pod(cx, "drain", "drain-blocker", "sleep 3600").await
    else {
        return;
    };
    let client = cluster::block_on(cluster::client()).unwrap();
    let node = cluster::block_on(cluster::server_node(&client));
    let nodes = kube::Api::<Node>::all(client);

    app.update_in(&mut vcx, |shell, window, cx| {
        shell.select_nav("Nodes".into(), "Nodes".into(), window, cx);
    });
    let mut node_uid = None;
    for _ in 0..40 {
        node_uid = app.update_in(&mut vcx, |shell, _, cx| shell.view.find_uid("", &node, cx));
        if node_uid.is_some() {
            break;
        }
        settle(&mut vcx, 500).await;
    }
    let node_uid = node_uid.expect("node listed");
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.view.select_uid(&node_uid, cx);
        shell.confirm_drain(window, cx);
    });
    settle(&mut vcx, 500).await;
    vcx.simulate_keystrokes("enter");
    // Under the load of the whole suite the drain can take well over a few
    // seconds; uncordoning before it cordons would leave the node cordoned.
    assert!(
        until_cordoned(&mut vcx, &nodes, &node, true).await,
        "the drain never cordoned {node}"
    );
    // The drain cordoned the node before refusing; open it again for the
    // other tests.
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.confirm_cordon(false, window, cx)
    });
    settle(&mut vcx, 500).await;
    vcx.simulate_keystrokes("enter");
    assert!(
        until_cordoned(&mut vcx, &nodes, &node, false).await,
        "uncordoning left {node} cordoned"
    );

    // A shell on the node, through a privileged pod.
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.open_node_shell(&node_uid, None, window, cx);
    });
    settle(&mut vcx, 15_000).await;
    let id = app.read_with(&vcx, |shell, _| shell.shells.last().map(|s| s.id).unwrap());
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.focus_shell(id, window, cx)
    });
    vcx.simulate_input("echo on-the-node");
    vcx.simulate_keystrokes("enter");
    settle(&mut vcx, 2000).await;
    app.update_in(&mut vcx, |shell, _, cx| shell.close_shell_tab(id, cx));
    settle(&mut vcx, 2000).await;

    // A local terminal with the context's kubeconfig.
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.open_terminal(window, cx)
    });
    settle(&mut vcx, 3000).await;
    let id = app.read_with(&vcx, |shell, _| shell.shells.last().map(|s| s.id).unwrap());
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.focus_shell(id, window, cx)
    });
    vcx.simulate_input("echo $KUBECONFIG");
    vcx.simulate_keystrokes("enter");
    settle(&mut vcx, 1500).await;
    vcx.simulate_input("exit");
    vcx.simulate_keystrokes("enter");
    settle(&mut vcx, 1500).await;
    app.update_in(&mut vcx, |shell, _, cx| shell.close_shells(|_| false, cx));
    settle(&mut vcx, 500).await;
}

#[gpui::test]
async fn mouse_drives_the_whole_window(cx: &mut TestAppContext) {
    click_everywhere(cx).await;
}

/// Points on a grid over the window, `step` apart.
fn grid(step: f32) -> Vec<gpui::Point<Pixels>> {
    let mut out = Vec::new();
    let mut y = 8.;
    while y < 900. {
        let mut x = 8.;
        while x < 1400. {
            out.push(point(px(x), px(y)));
            x += step;
        }
        y += step * 0.75;
    }
    out
}

async fn click_everywhere(cx: &mut TestAppContext) {
    let Some((mut vcx, app, uid)) = shell_on_pod(
        cx,
        "mouse",
        "mouse-pod",
        "while true; do echo tick; sleep 1; done",
    )
    .await
    else {
        return;
    };
    // Read-only: whatever the clicks start, nothing in the cluster changes.
    vcx.dispatch_action(ToggleReadOnly);
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.open_logs(&uid, None, false, window, cx);
        shell.open_shell(&uid, None, window, cx);
    });
    settle(&mut vcx, 4000).await;

    // Terminal selection: drag across the dock, then scroll it.
    let start = point(px(300.), px(760.));
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    for i in 1..=10 {
        let p = point(px(300. + 60. * i as f32), px(760. + 4. * i as f32));
        vcx.simulate_mouse_move(p, Some(MouseButton::Left), Modifiers::none());
    }
    vcx.simulate_mouse_up(
        point(px(900.), px(800.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    for y in [300., 760.] {
        vcx.simulate_event(ScrollEvent {
            position: point(px(700.), px(y)),
            delta: ScrollDelta::Lines(point(0., -5.)),
            ..Default::default()
        });
        vcx.simulate_event(ScrollEvent {
            position: point(px(700.), px(y)),
            delta: ScrollDelta::Lines(point(0., 5.)),
            ..Default::default()
        });
    }
    vcx.run_until_parked();

    // Every pages' controls: left clicks over the window, closing whatever
    // opens; right clicks open context menus.
    for nav in ["Pods", "Nodes", "Deployments", "Cluster", "Overview"] {
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.select_nav(nav.into(), nav.into(), window, cx);
        });
        settle(&mut vcx, 1500).await;
        for p in grid(56.) {
            vcx.simulate_click(p, Modifiers::none());
            vcx.simulate_keystrokes("escape");
        }
        for p in grid(140.) {
            vcx.simulate_mouse_down(p, MouseButton::Right, Modifiers::none());
            vcx.simulate_mouse_up(p, MouseButton::Right, Modifiers::none());
            vcx.run_until_parked();
            vcx.simulate_keystrokes("escape");
        }
        // The context may have been switched by a click: go back.
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.pick_context(cluster::CONTEXT.into(), window, cx);
        });
        settle(&mut vcx, 500).await;
    }
    tokio_free_wait(&mut vcx).await;
}

/// Let the last requests the clicks started finish.
async fn tokio_free_wait(vcx: &mut VisualTestContext) {
    vcx.background_executor
        .timer(Duration::from_millis(500))
        .await;
    vcx.run_until_parked();
}

#[gpui::test]
async fn port_forwards_page_hotbar_and_table_rows(cx: &mut TestAppContext) {
    forwards_hotbar_rows(cx).await;
}

/// Left then right click at `p`, closing whatever opened.
fn poke(vcx: &mut VisualTestContext, p: gpui::Point<Pixels>) {
    vcx.simulate_click(p, Modifiers::none());
    vcx.simulate_keystrokes("escape");
    vcx.simulate_mouse_down(p, MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(p, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    vcx.simulate_keystrokes("escape");
}

/// Like [`poke`], but picks the first item of whatever menu opens.
fn poke_menu(vcx: &mut VisualTestContext, p: gpui::Point<Pixels>) {
    for button in [MouseButton::Left, MouseButton::Right] {
        vcx.simulate_mouse_down(p, button, Modifiers::none());
        vcx.simulate_mouse_up(p, button, Modifiers::none());
        vcx.run_until_parked();
        vcx.simulate_keystrokes("down enter");
        vcx.simulate_keystrokes("escape");
    }
}

async fn forwards_hotbar_rows(cx: &mut TestAppContext) {
    use crate::backend::portforward::{ForwardSpec, ForwardTarget};
    let Some((mut vcx, app, _)) = shell_on_pod(
        cx,
        "forwards",
        "fwd-pod",
        "mkdir /www; echo hi > /www/index.html; httpd -f -p 8080 -h /www",
    )
    .await
    else {
        return;
    };
    // The pod runs (its readiness probe watches another port); a pod
    // forward doesn't need it Ready.
    // One forward that listens, one whose local port is taken.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let spec = |local_port| ForwardSpec {
        context: cluster::CONTEXT.into(),
        namespace: "default".into(),
        target: ForwardTarget::Pod("fwd-pod".into()),
        remote_port: 8080,
        local_port,
    };
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.start_port_forward(spec(None), false, window, cx);
        shell.start_port_forward(
            spec(Some(taken.local_addr().unwrap().port())),
            false,
            window,
            cx,
        );
        let nav = crate::ui::port_forwards::NAV_ID;
        shell.select_nav(nav.into(), nav.into(), window, cx);
    });
    settle(&mut vcx, 3000).await;
    // Use the listening forward so its connection count changes.
    let port = app.read_with(&vcx, |shell, _| {
        shell.port_forwards.iter().find_map(|f| match f.status {
            crate::ui::port_forwards::ForwardStatus::Listening(p) => Some(p),
            _ => None,
        })
    });
    if let Some(port) = port {
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    }
    settle(&mut vcx, 1000).await;
    let mut y = 8.;
    while y < 900. {
        let mut x = 260.;
        while x < 1400. {
            poke(&mut vcx, point(px(x), px(y)));
            x += 48.;
        }
        y += 18.;
    }
    settle(&mut vcx, 500).await;

    // The hotbar column: context icons, their menus and the load menu.
    vcx.dispatch_action(ToggleReadOnly);
    let mut y = 4.;
    while y < 900. {
        for x in [12., 24., 36.] {
            poke(&mut vcx, point(px(x), px(y)));
            poke_menu(&mut vcx, point(px(x), px(y)));
        }
        y += 10.;
    }
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.pick_context(cluster::CONTEXT.into(), window, cx);
        shell.select_nav("Pods".into(), "Pods".into(), window, cx);
    });
    settle(&mut vcx, 2000).await;

    // Table rows: headers sort, rows select, double clicks open the drawer,
    // right clicks open the row menu.
    let mut y = 40.;
    while y < 600. {
        for x in [320., 520., 760., 1000.] {
            let p = point(px(x), px(y));
            poke(&mut vcx, p);
            vcx.simulate_event(gpui::MouseDownEvent {
                position: p,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
                click_count: 2,
                first_mouse: false,
            });
            vcx.simulate_event(gpui::MouseUpEvent {
                position: p,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
                click_count: 2,
            });
            vcx.run_until_parked();
            vcx.simulate_keystrokes("escape");
        }
        y += 14.;
    }
    settle(&mut vcx, 500).await;
}

#[gpui::test]
async fn drawer_charts_a_claims_usage(cx: &mut TestAppContext) {
    claim_usage(cx).await;
}

/// Kept samples of `claim` in the drawer's volume usage, waiting up to
/// `secs` for one the kubelet reported.
async fn until_usage(
    vcx: &mut VisualTestContext,
    app: &Entity<AppShell>,
    claim: &str,
    secs: u64,
) -> bool {
    for _ in 0..secs * 2 {
        let live = app.update_in(vcx, |shell, _, _| {
            shell
                .volume_usage
                .as_ref()
                .is_some_and(|v| v.current(claim).is_some_and(|u| u.used > 0))
        });
        if live {
            return true;
        }
        settle(vcx, 500).await;
    }
    false
}

async fn claim_usage(cx: &mut TestAppContext) {
    // A pod without claims shows no volume usage.
    let Some((mut vcx, app, _)) = shell_on_pod(cx, "claims", "no-claim-pod", "sleep 3600").await
    else {
        return;
    };
    settle(&mut vcx, 1000).await;
    assert!(app.update_in(&mut vcx, |shell, _, _| shell.volume_usage.is_none()));

    let client = cluster::block_on(async {
        cluster::pool()
            .await
            .unwrap()
            .client(Some(cluster::CONTEXT))
            .await
            .unwrap()
    });
    cluster::block_on(cluster::run_pod_with_claim(
        &client,
        "ui-claim-pod",
        "ui-claim",
    ));
    let mut uid = None;
    for _ in 0..60 {
        uid = app.update_in(&mut vcx, |shell, _, cx| {
            shell.view.find_uid("default", "ui-claim-pod", cx)
        });
        if uid.is_some() {
            break;
        }
        settle(&mut vcx, 500).await;
    }
    let uid = uid.expect("pod with a claim listed");

    // The pod's drawer charts its claim, linked to the PVC.
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.open_drawer(uid, window, cx);
    });
    assert!(until_usage(&mut vcx, &app, "ui-claim", 150).await);
    let (claims, links) = app.update_in(&mut vcx, |shell, _, _| {
        let v = shell.volume_usage.as_ref().unwrap();
        (v.claims.clone(), v.links)
    });
    assert_eq!(claims, ["ui-claim"]);
    assert!(links);

    // Following the link selects the PVC, whose drawer polls it too.
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.reveal_pvc("default", "ui-claim", window, cx);
    });
    let mut on_pvc = false;
    for _ in 0..60 {
        settle(&mut vcx, 500).await;
        on_pvc = app.update_in(&mut vcx, |shell, _, cx| {
            let ident = shell
                .selected_row
                .as_ref()
                .and_then(|u| shell.view.ident(u, cx));
            shell.nav_selected == "Persistent Volume Claims"
                && ident == Some(("default".to_owned(), "ui-claim".to_owned()))
        });
        if on_pvc {
            break;
        }
    }
    assert!(on_pvc, "the PVC is selected");
    assert!(until_usage(&mut vcx, &app, "ui-claim", 150).await);
    assert!(app.update_in(&mut vcx, |shell, _, _| {
        !shell.volume_usage.as_ref().unwrap().links
    }));

    // Closing the drawer stops the poller.
    app.update_in(&mut vcx, |shell, window, cx| {
        shell.clear_selection(window, cx)
    });
    assert!(app.update_in(&mut vcx, |shell, _, _| shell.volume_usage.is_none()));
}
