//! Context-menu actions on the selected objects: scale, rollout restart,
//! cordon/uncordon, drain and port forward. Each asks first, then reports
//! the outcome in a notification.

use std::cell::Cell;
use std::fmt::Write as _;
use std::rc::Rc;

use anyhow::Result;
use futures::future::BoxFuture;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::AppShell;
use crate::backend::actions::{self, DrainOpts, DrainReport, Scalable, Workload};
use crate::backend::portforward::{self, ForwardSpec, ForwardTarget, PortInfo};
use crate::backend::store::rows::qualified;
use crate::backend::{Backend, bridge};
use crate::ui::guard;
use crate::ui::resource_table::TargetRequest;
use crate::ui::theme::tokens;

/// How many targets a confirmation lists before "…and N more".
const SHOWN: usize = 8;

/// The first few targets as `namespace/name` (just `name` for
/// cluster-scoped kinds), one per line, then the context.
pub fn describe_targets(req: &TargetRequest, context: &str) -> String {
    let mut s = String::new();
    for (ns, name) in req.targets.iter().take(SHOWN) {
        let _ = writeln!(s, "{}", qualified(ns, name));
    }
    if req.targets.len() > SHOWN {
        let _ = writeln!(s, "…and {} more", req.targets.len() - SHOWN);
    }
    let _ = write!(s, "\nin context {context}.");
    s
}

/// Run `fut` (resolving to per-object failures) and report it: `done` on
/// success, else which of `total` objects failed to `verb`.
pub fn run_and_report(
    fut: BoxFuture<'static, Result<Vec<String>>>,
    done: String,
    verb: &'static str,
    label: String,
    total: usize,
    window: &Window,
    cx: &App,
) {
    window
        .spawn(cx, async move |cx| {
            let res = fut.await;
            let _ = cx.update(|window, cx| {
                let note = match res {
                    Ok(failed) if failed.is_empty() => Notification::success(done),
                    Ok(failed) => Notification::error(failed.join("\n"))
                        .title(format!("Failed to {verb} {} of {total}", failed.len())),
                    Err(e) => Notification::error(format!("{e:#}"))
                        .title(format!("Cannot {verb} {label}")),
                };
                window.push_notification(note, cx);
            });
        })
        .detach();
}

/// Ask with a plain confirmation; `on_ok` runs once the user agrees.
fn confirm(
    title: String,
    description: String,
    ok_text: &'static str,
    variant: ButtonVariant,
    on_ok: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let on_ok = Rc::new(on_ok);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let on_ok = on_ok.clone();
        alert
            .title(title.clone())
            .description(description.clone())
            .ok_text(ok_text)
            .ok_variant(variant)
            .show_cancel(true)
            .on_ok(move |_, window, cx| {
                on_ok(window, cx);
                true
            })
    });
}

/// A dialog's footer: Cancel and a primary `ok` button.
fn footer(ok: &'static str, variant: ButtonVariant) -> DialogFooter {
    DialogFooter::new()
        .child(DialogClose::new().child(Button::new("cancel").label("Cancel").outline()))
        .child(DialogAction::new().child(Button::new("ok").label(ok).with_variant(variant)))
}

/// A checkbox bound to `value`, which repaints the dialog when toggled.
fn check(id: &'static str, label: &'static str, value: &Rc<Cell<bool>>) -> Checkbox {
    let v = value.clone();
    Checkbox::new(id)
        .label(label)
        .checked(value.get())
        .on_click(move |checked, window, _| {
            v.set(*checked);
            window.refresh();
        })
}

/// A text field's value as a number, if it holds one.
fn parse<T: std::str::FromStr>(input: &Entity<InputState>, cx: &App) -> Option<T> {
    input.read(cx).value().trim().parse().ok()
}

impl AppShell {
    /// The selection and the active context, unless changes are blocked
    /// there (demo mode or read-only, which it says) or nothing is
    /// selected.
    fn action_targets(&self, window: &mut Window, cx: &mut App) -> Option<(TargetRequest, String)> {
        let req = self.view.selected_targets(cx)?;
        let context = self.active_context.as_ref()?.to_string();
        if guard::refuse(&context, window, cx) {
            return None;
        }
        Some((req, context))
    }

    /// Ask to rollout-restart the selected deployments, stateful sets or
    /// daemon sets.
    pub fn confirm_restart(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((req, context)) = self.action_targets(window, cx) else {
            return;
        };
        let Some(w) = Workload::from_kind(&req.kind) else {
            return;
        };
        let title = format!("Restart {}?", req.count_label());
        let description = format!(
            "{}\nTheir pods are replaced by a rolling update.",
            describe_targets(&req, &context)
        );
        confirm(
            title,
            description,
            "Restart",
            ButtonVariant::Primary,
            move |window, cx| {
                if guard::refuse(&context, window, cx) {
                    return;
                }
                let fut = req.for_each(context.clone(), cx, move |c, ns, name| {
                    actions::restart(c, w, ns, name)
                });
                let label = req.count_label();
                let done = format!("Restarted {label}");
                run_and_report(fut, done, "restart", label, req.targets.len(), window, cx);
            },
            window,
            cx,
        );
    }

    /// Ask for a replica count and set it on the selected deployments or
    /// stateful sets.
    pub fn confirm_scale(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((req, context)) = self.action_targets(window, cx) else {
            return;
        };
        let Some(kind) = Scalable::from_kind(&req.kind) else {
            return;
        };
        let current = self.view.selected_replicas(cx).unwrap_or(1);
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Replicas")
                .default_value(current.to_string())
        });
        let title = format!("Scale {}", req.count_label());
        let description = describe_targets(&req, &context);
        let first = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            let (req, context, ok_input) = (req.clone(), context.clone(), input.clone());
            let t = tokens(cx);
            dialog
                .title(title.clone())
                .w(px(420.))
                .child(
                    v_flex()
                        .gap_3()
                        .child(div().text_color(t.text_muted).child(description.clone()))
                        .child(
                            h_flex()
                                .gap_2()
                                .child("Replicas")
                                .child(div().w(px(120.)).child(Input::new(&input).small())),
                        ),
                )
                .footer(footer("Scale", ButtonVariant::Primary))
                .on_ok(move |_, window, cx| {
                    if guard::refuse(&context, window, cx) {
                        return true;
                    }
                    let Some(n) = parse::<u32>(&ok_input, cx) else {
                        return false;
                    };
                    let fut = req.for_each(context.clone(), cx, move |c, ns, name| {
                        actions::scale(c, kind, ns, name, n)
                    });
                    let label = req.count_label();
                    let done = format!("Scaled {label} to {n}");
                    run_and_report(fut, done, "scale", label, req.targets.len(), window, cx);
                    true
                })
        });
    }

    /// Ask to cordon (`on`) or uncordon the selected nodes.
    pub fn confirm_cordon(&self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((req, context)) = self.action_targets(window, cx) else {
            return;
        };
        let (verb, done_verb, ok) = if on {
            ("cordon", "Cordoned", "Cordon")
        } else {
            ("uncordon", "Uncordoned", "Uncordon")
        };
        let title = format!("{ok} {}?", req.count_label());
        let effect = if on {
            "New pods will not be scheduled on them; running pods stay."
        } else {
            "New pods can be scheduled on them again."
        };
        let description = format!("{}\n{effect}", describe_targets(&req, &context));
        confirm(
            title,
            description,
            ok,
            ButtonVariant::Primary,
            move |window, cx| {
                if guard::refuse(&context, window, cx) {
                    return;
                }
                let fut = req.for_each(context.clone(), cx, move |c, _, name| {
                    actions::set_unschedulable(c, name, on)
                });
                let label = req.count_label();
                let done = format!("{done_verb} {label}");
                run_and_report(fut, done, verb, label, req.targets.len(), window, cx);
            },
            window,
            cx,
        );
    }

    /// Ask to drain the selected nodes, with kubectl's options.
    pub fn confirm_drain(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((req, context)) = self.action_targets(window, cx) else {
            return;
        };
        let emptydir = Rc::new(Cell::new(false));
        let force = Rc::new(Cell::new(false));
        let title = format!("Drain {}?", req.count_label());
        let description = format!(
            "{}\nThey are cordoned, then their pods are evicted (respecting \
             disruption budgets). DaemonSet and static pods stay.",
            describe_targets(&req, &context)
        );
        window.open_dialog(cx, move |dialog, _, cx| {
            let (req, context) = (req.clone(), context.clone());
            let (ok_emptydir, ok_force) = (emptydir.clone(), force.clone());
            let t = tokens(cx);
            dialog
                .title(title.clone())
                .w(px(480.))
                .child(
                    v_flex()
                        .gap_3()
                        .child(div().text_color(t.text_muted).child(description.clone()))
                        .child(check(
                            "drain-emptydir",
                            "Delete emptyDir data (pods using it are evicted)",
                            &emptydir,
                        ))
                        .child(check(
                            "drain-force",
                            "Force: also evict pods no controller manages (they are not recreated)",
                            &force,
                        )),
                )
                .footer(footer("Drain", ButtonVariant::Danger))
                .on_ok(move |_, window, cx| {
                    if guard::refuse(&context, window, cx) {
                        return true;
                    }
                    let opts = DrainOpts {
                        delete_emptydir: ok_emptydir.get(),
                        force: ok_force.get(),
                    };
                    run_drain(&req, context.clone(), opts, window, cx);
                    true
                })
        });
    }

    /// Ask which port of the selected pod or service to forward, then
    /// start the forward.
    pub fn open_port_forward(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((req, context)) = self.action_targets(window, cx) else {
            return;
        };
        let [(namespace, name)] = req.targets.as_slice() else {
            return;
        };
        let target = match req.kind.as_str() {
            "Pod" => ForwardTarget::Pod(name.clone()),
            "Service" => ForwardTarget::Service(name.clone()),
            _ => return,
        };
        let namespace = namespace.clone();
        let list = {
            let (context, namespace, target) = (context.clone(), namespace.clone(), target.clone());
            Backend::global(cx).request(async move |pool| {
                portforward::list_ports(pool, context, namespace, target).await
            })
        };
        bridge::spawn_request_in(cx, window, list, move |_, res, window, cx| match res {
            Ok(ports) => {
                let spec = ForwardSpec {
                    context,
                    namespace,
                    target,
                    remote_port: 0,
                    local_port: None,
                };
                port_forward_dialog(spec, ports, window, cx);
            }
            Err(e) => window.push_notification(
                Notification::error(format!("{e:#}")).title("Cannot read ports"),
                cx,
            ),
        })
        .detach();
    }
}

/// Drain each node in turn, then report what happened.
fn run_drain(req: &TargetRequest, context: String, opts: DrainOpts, window: &Window, cx: &App) {
    let nodes: Vec<String> = req.targets.iter().map(|(_, n)| n.clone()).collect();
    let label = req.count_label();
    let fut = Backend::global(cx).request(async move |pool| {
        let client = pool.client(Some(&context)).await?;
        let mut out = Vec::with_capacity(nodes.len());
        for node in nodes {
            let res = actions::drain(client.clone(), node.clone(), opts).await;
            out.push((node, res));
        }
        Ok(out)
    });
    window
        .spawn(cx, async move |cx| {
            let res = fut.await;
            let _ = cx.update(|window, cx| {
                let note = match res {
                    Ok(reports) => drain_note(&label, &reports),
                    Err(e) => {
                        Notification::error(format!("{e:#}")).title(format!("Cannot drain {label}"))
                    }
                };
                window.push_notification(note, cx);
            });
        })
        .detach();
}

/// One notification for the drains of several nodes.
fn drain_note(label: &str, reports: &[(String, Result<DrainReport>)]) -> Notification {
    let mut ok = true;
    let mut body = String::new();
    for (node, res) in reports {
        match res {
            Err(e) => {
                ok = false;
                let _ = writeln!(body, "{node}: {e:#}");
            }
            Ok(r) if !r.refused.is_empty() => {
                ok = false;
                let _ = writeln!(body, "{node}: cordoned, nothing evicted. Blocked by:");
                for line in &r.refused {
                    let _ = writeln!(body, "  {line}");
                }
            }
            Ok(r) => {
                let _ = write!(body, "{node}: evicted {}, skipped {}", r.evicted, r.skipped);
                if r.pending > 0 {
                    let _ = write!(body, ", {} still terminating", r.pending);
                }
                let _ = writeln!(body);
                for line in &r.failed {
                    ok = false;
                    let _ = writeln!(body, "  {line}");
                }
            }
        }
    }
    let body = body.trim_end().to_owned();
    if ok {
        Notification::success(body).title(format!("Drained {label}"))
    } else {
        Notification::error(body).title(format!("Drain of {label} incomplete"))
    }
}

/// Pick the remote and local port of a forward to `spec`'s target.
#[allow(clippy::too_many_lines)]
fn port_forward_dialog(
    spec: ForwardSpec,
    ports: Vec<PortInfo>,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    let first_port = ports.first().map(|p| p.port);
    let remote = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Port")
            .default_value(first_port.map(|p| p.to_string()).unwrap_or_default())
    });
    let local = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Any free port")
            .default_value(
                first_port
                    .and_then(default_local)
                    .map(|p| p.to_string())
                    .unwrap_or_default(),
            )
    });
    let open = Rc::new(Cell::new(false));
    let shell = cx.entity().downgrade();
    let title = format!("Port forward {}", spec.target);
    let subtitle = format!("in {} · context {}", spec.namespace, spec.context);
    window.open_dialog(cx, move |dialog, _, cx| {
        let t = tokens(cx);
        let chips = ports.iter().enumerate().map(|(i, p)| {
            let (remote, local, port) = (remote.clone(), local.clone(), p.port);
            let label = p.name.as_ref().map_or_else(
                || format!("{}/{}", p.port, p.protocol),
                |n| format!("{n} {}/{}", p.port, p.protocol),
            );
            Button::new(("port", i))
                .small()
                .outline()
                .label(label)
                .on_click(move |_, window, cx| {
                    remote.update(cx, |s, cx| s.set_value(port.to_string(), window, cx));
                    let l = default_local(port)
                        .map(|p| p.to_string())
                        .unwrap_or_default();
                    local.update(cx, |s, cx| s.set_value(l, window, cx));
                })
        });
        let (ok_remote, ok_local, ok_open, ok_shell, ok_spec) = (
            remote.clone(),
            local.clone(),
            open.clone(),
            shell.clone(),
            spec.clone(),
        );
        dialog
            .title(title.clone())
            .w(px(460.))
            .child(
                v_flex()
                    .gap_3()
                    .child(div().text_color(t.text_muted).child(subtitle.clone()))
                    .when(!ports.is_empty(), |d| {
                        d.child(h_flex().flex_wrap().gap_1().children(chips))
                    })
                    .when(ports.is_empty(), |d| {
                        d.child(
                            div()
                                .text_color(t.text_muted)
                                .child("No ports are declared; enter one."),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().w(px(90.)).child("Remote port"))
                            .child(div().w(px(140.)).child(Input::new(&remote).small())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().w(px(90.)).child("Local port"))
                            .child(div().w(px(140.)).child(Input::new(&local).small())),
                    )
                    .child(check("pf-open", "Open in browser", &open)),
            )
            .footer(footer("Start", ButtonVariant::Primary))
            .on_ok(move |_, window, cx| {
                if guard::refuse(&ok_spec.context, window, cx) {
                    return true;
                }
                let Some(remote_port) = parse::<u16>(&ok_remote, cx).filter(|p| *p > 0) else {
                    return false;
                };
                let local_text = ok_local.read(cx).value().trim().to_owned();
                let local_port = if local_text.is_empty() {
                    None
                } else {
                    match local_text.parse::<u16>() {
                        Ok(p) => Some(p),
                        Err(_) => return false,
                    }
                };
                let spec = ForwardSpec {
                    remote_port,
                    local_port,
                    ..ok_spec.clone()
                };
                let open = ok_open.get();
                let _ = ok_shell.update(cx, |this, cx| {
                    this.start_port_forward(spec, open, window, cx);
                });
                true
            })
    });
}

/// The local port offered for remote port `port`: the same one, unless it
/// needs privileges to listen on.
fn default_local(port: u16) -> Option<u16> {
    (port >= 1024).then_some(port)
}

#[cfg(test)]
mod tests {
    use super::default_local;

    #[test]
    fn privileged_ports_get_any_local_port() {
        assert_eq!(default_local(8080), Some(8080));
        assert_eq!(default_local(80), None);
    }
}
