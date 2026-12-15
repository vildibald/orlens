use gpui_kit::assets::IconName;
use gpui_kit::base::SelectableText;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::select::Select;
use gpui_kit::component::table::{DataTable, TableDelegate, TableState};
#[allow(unused_imports)]
use gpui_kit::component::{Disableable as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ui::theme::ICON_BUTTON;

use super::overview::OverviewPage;
use super::resource_table::delegate::{
    CopyName, CopyQualifiedName, Cordon, DeleteSelected, Drain, OpenNodeShellWith, OpenShell,
    PortForward, Restart, Scale, SelectAll, ShowDetails, ShowLogs, Uncordon,
};
use super::resource_table::{ResourceView, each_table};
use super::{
    clusters,
    island::island,
    port_forwards,
    theme::{tokens, zpx},
};
use crate::app::{ApiResources, AppShell, ConnState, Contexts};
use crate::backend::discovery::API_NAV_PREFIX;
use crate::backend::store::demo;
use crate::backend::trust::{TrustRequest, TrustScope};
use crate::ui::guard;

pub const ALL_NAMESPACES: &str = "All namespaces";

pub fn render(shell: &AppShell, cx: &Context<AppShell>) -> Div {
    if shell.contexts_view_shown(cx)
        && let Contexts::Loaded(list) = &shell.contexts
    {
        return clusters::view(shell, list, cx);
    }
    // Forwards outlive their context, so they show without one.
    if shell.nav_selected == port_forwards::NAV_ID {
        return port_forwards_view(shell, cx);
    }
    // Demo mode shows its table without a context.
    if shell.active_context.is_none() && demo::demo_pods().is_none() {
        return island(cx).child(no_context(shell, cx));
    }
    let t = tokens(cx);
    let counts = shell
        .view
        .counts(cx)
        .map(|(rows, selected)| match selected {
            0 => rows.to_string(),
            n => format!("{rows} · {n} selected"),
        });

    let namespaced = shell.view_namespaced();
    let page = OverviewPage::is_page(&shell.nav_selected);
    let top_bar = h_flex()
        .h(px(40.))
        .px_2()
        .gap_2()
        .border_b_1()
        .border_color(t.separator)
        .child(
            div()
                .px_1()
                .font_weight(FontWeight::SEMIBOLD)
                .child(shell.nav_title.clone()),
        )
        .when_some(new_kind_button(shell, page, cx), Div::child)
        .when_some(counts, |d, c| {
            d.child(div().text_color(t.text_muted).child(c))
        })
        .child(div().flex_1())
        .child(namespace_picker(shell, namespaced, cx))
        .when(!page, |d| {
            d.child(div().w(px(240.)).child(Input::new(&shell.search).small()))
        });

    match (shell.active_conn(), &shell.view) {
        (Some(ConnState::Error(e)), ResourceView::None) => {
            return island(cx).child(top_bar).child(conn_error(shell, e, cx));
        }
        // Until the probe answers, the page has nothing to show: say so
        // rather than the nav item's placeholder.
        (Some(ConnState::Connecting), ResourceView::None) => {
            let name = shell.active_context.clone().unwrap_or_default();
            return island(cx)
                .child(top_bar)
                .child(placeholder(format!("Connecting to {name}…"), cx));
        }
        (Some(ConnState::NeedsTrust(req)), ResourceView::None) => {
            return island(cx).child(top_bar).child(needs_trust(req, cx));
        }
        (Some(ConnState::WaitingForLogin(url)), ResourceView::None) => {
            return island(cx)
                .child(top_bar)
                .child(waiting_for_login(shell, url.as_deref(), cx));
        }
        _ => {}
    }

    if page {
        let body = shell.overview.as_ref().map_or_else(
            || placeholder("Select a context to see this page.", cx),
            |p| div().flex_1().min_h_0().child(p.element()),
        );
        return island(cx).child(top_bar).child(body);
    }
    let body = each_table!(
        &shell.view,
        t => table(t),
        placeholder(no_view_message(shell), cx)
    );
    on_actions(island(cx).child(top_bar).child(body), cx)
}

/// Handle the table's actions (context menu and keys).
fn on_actions(el: Div, cx: &Context<AppShell>) -> Div {
    el.on_action(cx.listener(|this: &mut AppShell, _: &SelectAll, _, cx| {
        this.view.select_all(cx);
    }))
    .on_action(cx.listener(|this: &mut AppShell, _: &CopyName, _, cx| {
        this.copy_selection(false, cx);
    }))
    .on_action(
        cx.listener(|this: &mut AppShell, _: &CopyQualifiedName, _, cx| {
            this.copy_selection(true, cx);
        }),
    )
    .on_action(
        cx.listener(|this: &mut AppShell, _: &ShowDetails, window, cx| {
            this.sync_drawer(window, cx);
        }),
    )
    .on_action(
        cx.listener(|this: &mut AppShell, _: &ShowLogs, window, cx| {
            if let Some(uid) = this.view.cursor(cx) {
                this.open_logs(&uid, None, false, window, cx);
            }
        }),
    )
    .on_action(
        cx.listener(|this: &mut AppShell, _: &OpenShell, window, cx| {
            let Some(uid) = this.view.cursor(cx) else {
                return;
            };
            if matches!(this.view, ResourceView::Nodes(_)) {
                this.open_node_shell(&uid, None, window, cx);
            } else {
                this.open_shell(&uid, None, window, cx);
            }
        }),
    )
    .on_action(
        cx.listener(|this: &mut AppShell, a: &OpenNodeShellWith, window, cx| {
            if let Some(uid) = this.view.cursor(cx) {
                this.open_node_shell(&uid, Some(a.pod.clone().into()), window, cx);
            }
        }),
    )
    .on_action(
        cx.listener(|this: &mut AppShell, _: &DeleteSelected, window, cx| {
            this.confirm_delete(window, cx);
        }),
    )
    .on_action(cx.listener(|this: &mut AppShell, _: &Scale, window, cx| {
        this.confirm_scale(window, cx);
    }))
    .on_action(cx.listener(|this: &mut AppShell, _: &Restart, window, cx| {
        this.confirm_restart(window, cx);
    }))
    .on_action(cx.listener(|this: &mut AppShell, _: &Cordon, window, cx| {
        this.confirm_cordon(true, window, cx);
    }))
    .on_action(
        cx.listener(|this: &mut AppShell, _: &Uncordon, window, cx| {
            this.confirm_cordon(false, window, cx);
        }),
    )
    .on_action(cx.listener(|this: &mut AppShell, _: &Drain, window, cx| {
        this.confirm_drain(window, cx);
    }))
    .on_action(
        cx.listener(|this: &mut AppShell, _: &PortForward, window, cx| {
            this.open_port_forward(window, cx);
        }),
    )
}

/// The + button beside the page title: a new object of the page's kind,
/// from a template of its spec. `None` on pages that list no kind.
fn new_kind_button(shell: &AppShell, page: bool, cx: &Context<AppShell>) -> Option<Button> {
    if page {
        return None;
    }
    let info = shell.current_kind_info()?.clone();
    let blocked = shell
        .active_context
        .as_deref()
        .and_then(|ctx| guard::mutation_blocked(ctx, cx));
    let tooltip: SharedString = match blocked {
        Some(why) => format!("New {}: {why}", info.kind).into(),
        None => format!("New {} from a YAML template", info.kind).into(),
    };
    Some(
        Button::new("new-of-kind")
            .with_size(ICON_BUTTON)
            .ghost()
            .icon(Icon::new(IconName::Plus))
            .tooltip(tooltip)
            .disabled(blocked.is_some())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.yaml_new(Some(info.clone()), window, cx);
            })),
    )
}

/// The list of active port forwards, under a plain title bar.
fn port_forwards_view(shell: &AppShell, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let top_bar = h_flex()
        .h(px(40.))
        .px_2()
        .gap_2()
        .border_b_1()
        .border_color(t.separator)
        .child(
            div()
                .px_1()
                .font_weight(FontWeight::SEMIBOLD)
                .child(shell.nav_title.clone()),
        )
        .when(!shell.port_forwards.is_empty(), |d| {
            d.child(
                div()
                    .text_color(t.text_muted)
                    .child(shell.port_forwards.len().to_string()),
            )
        });
    island(cx)
        .child(top_bar)
        .child(port_forwards::render(shell, cx))
}

/// The namespace selector (or the namespaces the custom filter sets) and
/// the button editing custom namespaces.
fn namespace_picker(shell: &AppShell, namespaced: bool, cx: &Context<AppShell>) -> Div {
    let edit = Button::new("custom-namespaces")
        .with_size(ICON_BUTTON)
        .ghost()
        .icon(Icon::new(IconName::Tags))
        .tooltip("Custom namespaces…")
        .on_click(cx.listener(|this, _, window, cx| {
            this.open_custom_namespaces_editor(window, cx);
        }));
    h_flex()
        .gap_1()
        .child(namespace_select(shell, namespaced, cx))
        .child(edit)
}

fn namespace_select(shell: &AppShell, namespaced: bool, cx: &Context<AppShell>) -> AnyElement {
    let t = tokens(cx);
    // A custom namespace narrows cluster-scoped kinds too.
    let enabled = namespaced || !shell.custom_ns_defs.is_empty();
    shell.pinned_namespaces().map_or_else(
        || {
            div()
                .w(px(200.))
                .child(
                    Select::new(&shell.namespace_select)
                        .small()
                        // Cluster-scoped kinds have no namespace to pick.
                        .disabled(!enabled)
                        .search_placeholder("Filter namespaces…")
                        .menu_width(px(360.))
                        .menu_max_h(px(320.)),
                )
                .into_any_element()
        },
        |pinned| {
            let tip = format!("Namespaces set by the filter: {}", pinned.join(", "));
            div()
                .id("pinned-namespaces")
                .w(px(200.))
                .px_2()
                .text_color(t.text_muted)
                .child(div().truncate().child(pinned.join(", ")))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .into_any_element()
        },
    )
}

/// Why the selected nav item shows no table.
fn no_view_message(shell: &AppShell) -> &'static str {
    if shell
        .nav_selected
        .starts_with(crate::backend::filters::FILTER_NAV_PREFIX)
        && shell.active_filter().is_none()
    {
        return "This custom filter no longer exists.";
    }
    if !shell.base_nav().starts_with(API_NAV_PREFIX) {
        return "Not implemented yet for this resource.";
    }
    match (&shell.api_resources, shell.selected_api_resource()) {
        (ApiResources::Loaded(_), None) => "This resource is not served by this cluster.",
        (ApiResources::Error(_), _) => "API discovery failed.",
        _ => "Loading…",
    }
}

fn placeholder(msg: impl Into<SharedString>, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .text_color(t.text_muted)
        .child(msg.into())
}

/// The live table: rows are virtualized, so only visible ones are built.
fn table<D: TableDelegate>(state: &Entity<TableState<D>>) -> Div {
    v_flex().flex_1().min_h_0().child(
        DataTable::new(state)
            .small()
            .bordered(false)
            .stripe(false)
            .accessibility_label("Resources"),
    )
}

/// Shown instead of the table when the active context cannot be reached.
fn conn_error(shell: &AppShell, err: &str, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let name = shell.active_context.clone().unwrap_or_default();
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .p_6()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.danger)
                .child(format!("Cannot connect to {name}")),
        )
        .child(
            div()
                .max_w(px(640.))
                .text_color(t.text_muted)
                .font_family(t.font_mono)
                .text_size(zpx(12.))
                .child(err.to_owned()),
        )
        .child(
            Button::new("retry-connect")
                .small()
                .primary()
                .label("Retry")
                .on_click(cx.listener(|this, _, window, cx| this.retry(window, cx))),
        )
}

/// Asks whether the active context may run the auth program its
/// kubeconfig names: what runs, from where, and for which issuer.
fn needs_trust(req: &TrustRequest, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let name = SharedString::from(req.context.clone());
    // What runs can be long (many args, env): it scrolls, so the title,
    // warning and buttons stay visible on small screens.
    v_flex()
        .flex_1()
        .min_h_0()
        .items_center()
        .justify_center()
        .gap_3()
        .p_6()
        .child(
            div()
                .flex_shrink_0()
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("Run auth program for {}?", req.context)),
        )
        .child(
            div()
                .id("trust-details")
                .min_h_0()
                .max_w(px(680.))
                .px_2()
                .overflow_y_scroll()
                .child(trust_details(req, cx)),
        )
        .child(div().flex_shrink_0().max_w(px(640.)).text_color(t.warning).child(
            "This runs a program on your computer. Only trust kubeconfigs from people you trust.",
        ))
        .child(
            h_flex()
                .flex_shrink_0()
                .flex_wrap()
                .justify_center()
                .gap_2()
                .child(
                    Button::new("trust-connect")
                        .small()
                        .primary()
                        .label("Trust and connect")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.trust_and_connect(TrustScope::Pin, window, cx);
                        })),
                )
                .when_some(req.source_label.clone(), |d, label| {
                    d.child(
                        Button::new("trust-source")
                            .small()
                            .outline()
                            .label(format!("Always trust {label}"))
                            .tooltip(
                                "Run auth programs from it without asking, \
                                 also after it changes or gains files",
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trust_and_connect(TrustScope::Source, window, cx);
                            })),
                    )
                })
                .when_some(req.folder_label.clone(), |d, label| {
                    d.child(
                        Button::new("trust-folder")
                            .small()
                            .outline()
                            .label(format!("Always trust {label}"))
                            .tooltip(
                                "Run auth programs from every kubeconfig in this folder \
                                 without asking, also files added later",
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trust_and_connect(TrustScope::Folder, window, cx);
                            })),
                    )
                })
                .child(
                    Button::new("trust-cancel")
                        .small()
                        .outline()
                        .label("Cancel")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.disconnect(&name, window, cx);
                        })),
                ),
        )
}

/// What the trust prompt's auth program runs: from where, its command
/// line and env, and the OIDC issuer and client it signs in to.
fn trust_details(req: &TrustRequest, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let mono = |s: String| {
        div()
            .max_w(px(640.))
            .font_family(t.font_mono)
            .text_size(zpx(12.))
            .child(s)
    };
    let env = req
        .run
        .env
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ");
    v_flex()
        .gap_3()
        .items_center()
        .child(
            div()
                .text_color(t.text_muted)
                .child(format!("User {} in {} runs:", req.user, req.location)),
        )
        .child(mono(req.run.command_line()))
        .when(!env.is_empty(), |d| {
            d.child(mono(format!("env: {env}")).text_color(t.text_muted))
        })
        .when_some(req.run.issuer(), |d, issuer| {
            let host = url_host(issuer).unwrap_or(issuer).to_owned();
            d.child(
                div()
                    .text_color(t.text_muted)
                    .child(format!("OIDC issuer: {host}")),
            )
        })
        .when_some(req.run.client_id(), |d, id| {
            d.child(
                div()
                    .text_color(t.text_muted)
                    .child(format!("Client ID: {id}")),
            )
        })
}

/// The host of `url`, if it has one.
fn url_host(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty()).then_some(host)
}

/// Shown while the active context's exec plugin waits for an interactive
/// login: the URL it printed, if any, and a way to give up.
///
/// The URL comes from the plugin's output, so it is only shown and copied,
/// never opened: a replaced plugin binary must not get a one-click link to a
/// page of its choosing.
fn waiting_for_login(shell: &AppShell, url: Option<&str>, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let name = shell.active_context.clone().unwrap_or_default();
    let hint = if url.is_some() {
        "Copy the login URL into your browser to sign in."
    } else {
        "Finish signing in in the browser window that opened."
    };
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .p_6()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("Waiting for login to {name}…")),
        )
        .child(div().text_color(t.text_muted).child(hint))
        .when_some(url, |d, url| {
            d.child(
                div()
                    .max_w(px(640.))
                    .text_color(t.text_muted)
                    .font_family(t.font_mono)
                    .text_size(zpx(12.))
                    .child(SelectableText::new("login-url", url.to_owned())),
            )
        })
        .child(
            h_flex()
                .gap_2()
                .when_some(url, |d, url| {
                    let url = url.to_owned();
                    d.child(
                        Button::new("copy-login-url")
                            .small()
                            .primary()
                            .icon(Icon::new(IconName::Copy))
                            .label("Copy login URL")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                            }),
                    )
                })
                .child(
                    Button::new("cancel-login")
                        .small()
                        .outline()
                        .label("Cancel")
                        .on_click(move |_, _, cx| AppShell::cancel_login(&name, cx)),
                ),
        )
}

/// Shown while no context is active: how to load a kubeconfig or pick a context.
fn no_context(shell: &AppShell, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let (title, hint, error) = match &shell.contexts {
        Contexts::Loading => ("Loading kubeconfig…", None, None),
        Contexts::Error(e) => ("Cannot load kubeconfig", None, Some(e.clone())),
        Contexts::Loaded(list) if list.is_empty() => (
            "No kubeconfig loaded",
            Some("No default kubeconfig found (KUBECONFIG or ~/.kube/config)."),
            None,
        ),
        Contexts::Loaded(_) => (
            "No context selected",
            Some(
                "Pick a context from the contexts list (top hotbar button), or load another kubeconfig.",
            ),
            None,
        ),
    };
    let loading = matches!(shell.contexts, Contexts::Loading);
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .p_6()
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
        .when_some(hint, |d, h| {
            d.child(div().text_color(t.text_muted).child(h))
        })
        .when_some(error, |d, e| {
            d.child(
                div()
                    .max_w(px(640.))
                    .text_color(t.danger)
                    .font_family(t.font_mono)
                    .text_size(zpx(12.))
                    .child(e),
            )
        })
        .when(!loading, |d| {
            d.child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("load-file")
                            .small()
                            .primary()
                            .label("Load file…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_kubeconfig(false, window, cx);
                            })),
                    )
                    .child(
                        Button::new("load-folder")
                            .small()
                            .outline()
                            .label("Load folder…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_kubeconfig(true, window, cx);
                            })),
                    )
                    .child(
                        Button::new("paste-yaml")
                            .small()
                            .outline()
                            .label("Paste YAML…")
                            .on_click(cx.listener(|_, _, window, cx| {
                                AppShell::paste_kubeconfig(window, cx);
                            })),
                    ),
            )
        })
}
