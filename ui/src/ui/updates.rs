//! The app's own updates: looking, installing and going back.
use super::actions::idle;
use super::*;

impl Root {
    /// Looks for an update now and every few hours. Only an app bundle updates itself.
    pub(super) fn watch_updates(&self, cx: &mut Context<Self>) {
        if update::running_app().is_none() {
            return;
        }
        cx.spawn(async move |this, cx| loop {
            let wanted = cx.background_spawn(async { crate::setup::config().is_ok_and(|c| c.is("check_updates", &json!(true))) }).await;
            if this.update(cx, |t, cx| if wanted { t.check_updates(false, cx) }).is_err() {
                return;
            }
            cx.background_executor().timer(update::EVERY).await;
        })
        .detach();
    }

    /// `manual`: the user asked, so "up to date" and errors are shown.
    pub(super) fn check_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        if matches!(self.update.status, UpdateStatus::Checking | UpdateStatus::Installing) {
            return;
        }
        if update::running_app().is_none() {
            return;
        }
        self.update.status = UpdateStatus::Checking;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { update::check() }).await;
            let _ = this.update(cx, |t, cx| {
                t.update.status = match found {
                    Ok(Some(r)) => {
                        if manual {
                            t.update.dismissed = None;
                        }
                        UpdateStatus::Available(r)
                    }
                    Ok(None) => {
                        if manual {
                            t.show_info(format!("Firdock {} is the latest version.", update::current()), cx);
                        }
                        UpdateStatus::UpToDate
                    }
                    // A quiet background check that can't reach the feed isn't worth a message.
                    Err(e) if manual => UpdateStatus::Failed(e),
                    Err(_) => UpdateStatus::Idle,
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn install_update(&mut self, cx: &mut Context<Self>) {
        let UpdateStatus::Available(r) = self.update.status.clone() else { return };
        self.update.status = UpdateStatus::Installing;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let ready = cx.background_spawn(async move { update::prepare(&r) }).await;
            // Quitting would cut off what's running.
            idle(cx).await;
            let res = match ready {
                Ok(app) => cx.background_spawn(async move { update::swap_and_relaunch(&app) }).await,
                Err(e) => Err(e),
            };
            if let Err(e) = res {
                let _ = this.update(cx, |t, cx| {
                    t.update.status = UpdateStatus::Failed(e);
                    cx.notify();
                });
                return;
            }
            // The new version opens as this one quits, also when its window was closed meanwhile. The engine keeps
            // running.
            idle(cx).await;
            let _ = cx.update(|cx| { cx.set_global(super::actions::Relaunch); cx.quit(); });
        })
        .detach();
    }

    /// What a new version has to wait for.
    fn doing_now(&self, cx: &App) -> Option<SharedString> {
        self.actions.work.read(cx).running().next().map(|j| j.title.clone())
    }

    pub(super) fn roll_back_update(&mut self, cx: &mut Context<Self>) {
        if let Some(doing) = self.doing_now(cx) {
            self.show_info(format!("Firdock goes back once this is finished: {doing}."), cx);
        }
        cx.spawn(async move |this, cx| {
            idle(cx).await;
            let _ = match update::roll_back() {
                Ok(()) => cx.update(|cx| { cx.set_global(super::actions::Relaunch); cx.quit(); }),
                Err(e) => this.update(cx, |t, cx| t.show_error(e, cx)),
            };
        })
        .detach();
    }

    /// The card above the toasts: an update to install, its progress or failure, or what changed after one.
    pub(super) fn render_update(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let u = &self.update;
        let (title, body, tint, actions): (String, String, Rgba, Vec<AnyElement>) = if let Some((v, notes)) = &u.whats_new {
            let mut actions = vec![button("upd-ok", "Got it", true)
                .on_click(cx.listener(|t, _, _, cx| {
                    t.update.whats_new = None;
                    cx.notify();
                }))
                .into_any_element()];
            if let Some((_, old)) = update::previous() {
                actions.push(button("upd-back", &format!("Back to {old}"), false).on_click(cx.listener(|t, _, _, cx| t.roll_back_update(cx))).into_any_element());
            }
            let body = if notes.is_empty() { "You're on the latest version.".to_string() } else { notes.clone() };
            (format!("Firdock updated to {v}"), body + " The engine moves to it the next time it restarts.", accent(), actions)
        } else {
            match &u.status {
                UpdateStatus::Available(r) if u.dismissed.as_ref() != Some(&r.version) => (
                    if r.critical { format!("Important update: Firdock {}", r.version) } else { format!("Firdock {} is available", r.version) },
                    if r.notes.is_empty() { "A new version is ready to install.".into() } else { r.notes.clone() },
                    if r.critical { red() } else { accent() },
                    vec![
                        button("upd-install", "Install & Relaunch", true).on_click(cx.listener(|t, _, _, cx| t.install_update(cx))).into_any_element(),
                        button("upd-later", "Later", false)
                            .on_click(cx.listener(|t, _, _, cx| {
                                if let UpdateStatus::Available(r) = &t.update.status {
                                    t.update.dismissed = Some(r.version.clone());
                                }
                                cx.notify();
                            }))
                            .into_any_element(),
                    ],
                ),
                UpdateStatus::Installing => {
                    let when = self.doing_now(cx).map_or("in a moment".to_string(), |doing| format!("once this is finished: {doing}"));
                    ("Installing the update…".into(), format!("Firdock relaunches {when}. Your containers keep running."), accent(), vec![])
                }
                UpdateStatus::Failed(e) => (
                    "Couldn't update Firdock".into(),
                    e.clone(),
                    red(),
                    vec![button("upd-close", "Close", false)
                        .on_click(cx.listener(|t, _, _, cx| {
                            t.update.status = UpdateStatus::Idle;
                            cx.notify();
                        }))
                        .into_any_element()],
                ),
                _ => return None,
            }
        };
        Some(
            div()
                .id("update-card")
                .access(|a| a.role(AccessRole::Status).said(false))
                .w(px(344.))
                .flex()
                .items_start()
                .gap_3()
                .p_3()
                .rounded_xl()
                .bg(card())
                .border_1()
                .border_color(Hsla::from(tint).opacity(0.35))
                .shadow_lg()
                .occlude()
                .child(
                    div()
                        .flex_none()
                        .size(px(34.))
                        .rounded_lg()
                        .bg(Hsla::from(tint).opacity(0.14))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon("refresh", 17.).text_color(tint)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(div().text_sm().text_color(text()).child(title))
                        .child(div().text_xs().text_color(muted()).child(body))
                        .when(!actions.is_empty(), |d| d.child(div().mt_2().flex().gap_2().children(actions))),
                )
                .into_any_element(),
        )
    }
}
