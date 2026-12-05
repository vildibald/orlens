//! "Loaded kubeconfigs" dialog body: every kubeconfig loaded in the app, the
//! contexts it provides, whether its auth programs are always trusted, and
//! remove and stop-trusting actions.

use gpui_kit::component::button::{Button, ButtonVariants as _};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::theme::{tokens, zpx};
use crate::app::AppShell;
use crate::backend::clients::{LoadedSource, SourceInfo};
use crate::backend::kubeconfig::Source;
use crate::backend::{Backend, bridge};

enum Rows {
    Loading,
    Loaded(Vec<SourceInfo>),
    Error(String),
}

pub struct KubeconfigManager {
    shell: WeakEntity<AppShell>,
    rows: Rows,
    /// Error of the last remove, shown above the list.
    error: Option<String>,
    task: Task<()>,
}

impl KubeconfigManager {
    pub fn new(shell: WeakEntity<AppShell>, cx: &Context<Self>) -> Self {
        let mut this = Self {
            shell,
            rows: Rows::Loading,
            error: None,
            task: Task::ready(()),
        };
        this.refresh(cx);
        this
    }

    fn refresh(&mut self, cx: &Context<Self>) {
        let list = Backend::global(cx).request(async |pool| pool.list_sources().await);
        self.task = bridge::spawn_request(cx, list, |this: &mut Self, res, _| {
            this.rows = match res {
                Ok(list) => Rows::Loaded(list),
                Err(e) => Rows::Error(format!("{e:#}")),
            };
        });
    }

    /// Stop always trusting `source`'s auth programs.
    fn untrust(&mut self, source: LoadedSource, cx: &Context<Self>) {
        let untrust =
            Backend::global(cx).request(async move |pool| pool.untrust_source(source).await);
        self.error = None;
        self.task = bridge::spawn_request(cx, untrust, |this: &mut Self, res, cx| {
            if let Err(e) = res {
                this.error = Some(format!("{e:#}"));
            }
            this.refresh(cx);
        });
    }

    fn remove(&mut self, source: LoadedSource, window: &Window, cx: &Context<Self>) {
        let remove =
            Backend::global(cx).request(async move |pool| pool.remove_source(source).await);
        self.error = None;
        self.task = cx.spawn_in(window, async move |this, cx| {
            let res = remove.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match res {
                    Ok(summary) => {
                        let _ = this.shell.update(cx, |shell, cx| {
                            shell.on_kubeconfig_loaded(Ok(summary), window, cx);
                            cx.notify();
                        });
                    }
                    Err(e) => this.error = Some(format!("{e:#}")),
                }
                this.refresh(cx);
                cx.notify();
            });
        });
    }
}

/// Kind badge and path shown for a source.
fn describe(source: &LoadedSource) -> (&'static str, String) {
    match source {
        LoadedSource::Source(Source::File(p)) => ("File", p.display().to_string()),
        LoadedSource::Source(Source::Folder(p)) => ("Folder", p.display().to_string()),
        LoadedSource::Source(Source::Raw(_)) => ("Pasted", "(this session only)".to_owned()),
        LoadedSource::Pasted(p) => ("Pasted", p.display().to_string()),
    }
}

impl Render for KubeconfigManager {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let muted = |msg: String| div().py_2().text_color(t.text_muted).child(msg);
        let body = match &self.rows {
            Rows::Loading => muted("Loading…".into()).into_any_element(),
            Rows::Error(e) => div()
                .text_color(t.danger)
                .child(e.clone())
                .into_any_element(),
            Rows::Loaded(list) if list.is_empty() => muted(
                "No kubeconfigs loaded in orlens. The default kubeconfig \
                 (KUBECONFIG or ~/.kube/config) is always used and is not listed."
                    .into(),
            )
            .into_any_element(),
            Rows::Loaded(list) => v_flex()
                .id("kubeconfig-sources")
                .max_h(zpx(420.))
                .overflow_y_scroll()
                .children(list.iter().enumerate().map(|(i, info)| row(i, info, cx)))
                .into_any_element(),
        };
        v_flex()
            .gap_2()
            .when_some(self.error.clone(), |d, e| {
                d.child(div().text_color(t.danger).child(e))
            })
            .child(body)
    }
}

/// One loaded kubeconfig: kind, path, contexts and actions.
fn row(i: usize, info: &SourceInfo, cx: &Context<KubeconfigManager>) -> Div {
    let t = tokens(cx);
    let (kind, path) = describe(&info.source);
    let (detail, failed) = match &info.contexts {
        Ok(names) => (names.join(", "), false),
        Err(e) => (e.clone(), true),
    };
    let source = info.source.clone();
    let untrust = info.source.clone();
    h_flex()
        .py_2()
        .gap_3()
        .when(i > 0, |d| d.border_t_1().border_color(t.separator))
        .child(
            div()
                .w(zpx(52.))
                .flex_shrink_0()
                .text_size(zpx(11.))
                .text_color(t.text_muted)
                .child(kind),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .font_family(t.font_mono)
                                .text_size(zpx(12.))
                                .child(path),
                        )
                        .when(info.trusted, |d| {
                            d.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(zpx(11.))
                                    .text_color(t.warning)
                                    .child("Trusted"),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(zpx(12.))
                        .text_color(if failed { t.danger } else { t.text_muted })
                        .child(detail),
                ),
        )
        .when(info.trusted, |d| {
            d.child(
                Button::new(("untrust-kubeconfig", i))
                    .small()
                    .ghost()
                    .label("Stop trusting")
                    .tooltip("Ask again before running its auth programs")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.untrust(untrust.clone(), cx);
                    })),
            )
        })
        .child(
            Button::new(("remove-kubeconfig", i))
                .small()
                .ghost()
                .label("Remove")
                .tooltip(match &info.source {
                    LoadedSource::Pasted(_) => "Delete orlens's saved copy",
                    LoadedSource::Source(_) => "Stop loading it (the file is not deleted)",
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.remove(source.clone(), window, cx);
                })),
        )
}
