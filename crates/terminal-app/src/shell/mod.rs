pub mod model;

use std::collections::HashMap;
use std::time::Instant;

use gpui::{
    AppContext, Context, Entity, IntoElement, KeyDownEvent, KeyUpEvent, Render, SharedString,
    Window, div, prelude::*, px, rgb,
};
use terminal_core::{FullSnapshot, SessionId};

use super::{
    AppArgs, BenchmarkConfig, TabAcceptanceAction, TabAcceptanceMetrics, TermsteadView,
    WorkerCommand, WorkerHandle, WorkerUpdate,
};
use crate::commands::{AppCommand, CommandAvailability, CommandRouter, KeySample, ModifierSet};
use model::{PaneId, TabId, TabState, WorkspaceState};

struct TabRuntime {
    pane_id: PaneId,
    session_id: SessionId,
    terminal: Entity<TermsteadView>,
}

pub struct WindowShell {
    worker: WorkerHandle,
    workspace: WorkspaceState,
    runtimes: HashMap<TabId, TabRuntime>,
    pending_tabs: HashMap<PaneId, bool>,
    args: AppArgs,
    benchmark: BenchmarkConfig,
    started: Instant,
    consumed_key: Option<String>,
    status: Option<String>,
}

impl WindowShell {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        snapshot: FullSnapshot,
        worker: WorkerHandle,
        pane_id: PaneId,
        args: &AppArgs,
        benchmark: BenchmarkConfig,
        started: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let session_id = snapshot.session_id;
        let title = tab_title(&snapshot.title, session_id);
        let terminal = cx.new(|cx| {
            TermsteadView::new(
                snapshot,
                worker.clone(),
                pane_id,
                true,
                args,
                benchmark.clone(),
                started,
                window,
                cx,
            )
            .expect("validated initial terminal snapshot")
        });
        let workspace = WorkspaceState::new_single_with_pane(pane_id, session_id, title);
        let tab_id = workspace
            .active_tab_id()
            .expect("initial workspace has an active tab");
        Self {
            worker,
            workspace,
            runtimes: HashMap::from([(
                tab_id,
                TabRuntime {
                    pane_id,
                    session_id,
                    terminal,
                },
            )]),
            pending_tabs: HashMap::new(),
            args: args.clone(),
            benchmark,
            started,
            consumed_key: None,
            status: None,
        }
    }

    pub(crate) fn pump_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let updates = self.worker.drain();
        let mut shell_changed = false;
        for update in updates {
            match update {
                WorkerUpdate::BindingReady { pane_id, snapshot } => {
                    self.install_tab(pane_id, snapshot, window, cx);
                    shell_changed = true;
                }
                WorkerUpdate::Title { pane_id, title } => {
                    if let Some(tab_id) = self.workspace.tab_ids().into_iter().find(|tab_id| {
                        self.workspace
                            .tab_by_id(*tab_id)
                            .is_some_and(|tab| tab.pane_id() == pane_id)
                    }) && let Some(tab) = self.workspace.tab_by_id_mut(tab_id)
                    {
                        tab.set_title(tab_title(&title, tab.session_id()));
                        shell_changed = true;
                    }
                }
                WorkerUpdate::BindingFailed { pane_id, error } => {
                    self.pending_tabs.remove(&pane_id);
                    self.status = Some(error.clone());
                    eprintln!("termstead: terminal tab creation failed: {error}");
                    shell_changed = true;
                }
                update @ (WorkerUpdate::Snapshot { .. }
                | WorkerUpdate::Deltas { .. }
                | WorkerUpdate::Error { .. }
                | WorkerUpdate::Disconnected { .. }) => {
                    if let Some(pane_id) = update_pane_id(&update) {
                        if self.active_pane_id() == Some(pane_id)
                            && let Some(runtime) = self.runtime_for_pane(pane_id)
                        {
                            runtime
                                .terminal
                                .update(cx, |view, cx| view.apply_updates([update], cx));
                        }
                    } else if let WorkerUpdate::Disconnected { error, .. } = update {
                        self.status = Some(format!("terminald disconnected: {error}"));
                        shell_changed = true;
                    }
                }
            }
        }
        if shell_changed {
            cx.notify();
        }
    }

    fn install_tab(
        &mut self,
        pane_id: PaneId,
        snapshot: FullSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(activate) = self.pending_tabs.remove(&pane_id) else {
            return;
        };
        let activate = activate || self.workspace.active_tab_id().is_none();
        if activate
            && let Some(active_id) = self.workspace.active_tab_id()
            && let Some(runtime) = self.runtimes.get_mut(&active_id)
        {
            runtime
                .terminal
                .update(cx, |view, cx| view.deactivate(window, cx));
        }

        let session_id = snapshot.session_id;
        let title = tab_title(&snapshot.title, session_id);
        let terminal = cx.new(|cx| {
            TermsteadView::new(
                snapshot,
                self.worker.clone(),
                pane_id,
                activate,
                &self.args,
                self.benchmark.clone(),
                self.started,
                window,
                cx,
            )
            .expect("validated newly-created terminal snapshot")
        });
        let tab_id = self
            .workspace
            .add_tab(TabState::with_pane(pane_id, session_id, title));
        self.runtimes.insert(
            tab_id,
            TabRuntime {
                pane_id,
                session_id,
                terminal,
            },
        );
        if activate {
            self.workspace.activate(tab_id);
        }
        self.worker
            .send(pane_id, WorkerCommand::SetVisible(activate));
        self.status = None;
    }

    fn request_new_tab(&mut self) {
        let pane_id = PaneId::new();
        for activate in self.pending_tabs.values_mut() {
            *activate = false;
        }
        self.pending_tabs.insert(pane_id, true);
        if !self.worker.send(pane_id, WorkerCommand::CreateSession) {
            self.pending_tabs.remove(&pane_id);
            self.status = Some("unable to request a new terminal".to_owned());
        }
    }

    fn activate_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.active_tab_id() == Some(tab_id) {
            return;
        }
        for activate in self.pending_tabs.values_mut() {
            *activate = false;
        }
        if let Some(old_id) = self.workspace.active_tab_id()
            && let Some(runtime) = self.runtimes.get_mut(&old_id)
        {
            runtime
                .terminal
                .update(cx, |view, cx| view.deactivate(window, cx));
        }
        if !self.workspace.activate(tab_id) {
            return;
        }
        if let Some(runtime) = self.runtimes.get_mut(&tab_id) {
            runtime
                .terminal
                .update(cx, |view, cx| view.activate(window, cx));
        }
        cx.notify();
    }

    fn close_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.workspace.tab_by_id(tab_id).cloned() else {
            return;
        };
        let was_active = self.workspace.active_tab_id() == Some(tab_id);
        if was_active {
            for activate in self.pending_tabs.values_mut() {
                *activate = false;
            }
        }
        if was_active && let Some(runtime) = self.runtimes.get_mut(&tab_id) {
            runtime
                .terminal
                .update(cx, |view, cx| view.deactivate(window, cx));
        }
        self.worker.send(tab.pane_id(), WorkerCommand::CloseBinding);
        self.runtimes.remove(&tab_id);
        self.workspace.remove_tab(tab_id);
        if was_active
            && let Some(new_active) = self.workspace.active_tab_id()
            && let Some(runtime) = self.runtimes.get_mut(&new_active)
        {
            runtime
                .terminal
                .update(cx, |view, cx| view.activate(window, cx));
        }
        cx.notify();
    }

    fn dispatch_command(
        &mut self,
        command: AppCommand,
        targeted_tab: Option<TabId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            AppCommand::NewTab => self.request_new_tab(),
            AppCommand::CloseTab => {
                if let Some(tab_id) = targeted_tab.or(self.workspace.active_tab_id()) {
                    self.close_tab(tab_id, window, cx);
                }
            }
            AppCommand::NextTab => {
                if let Some(tab_id) = self.workspace.next_tab() {
                    self.activate_tab(tab_id, window, cx);
                }
            }
            AppCommand::PreviousTab => {
                if let Some(tab_id) = self.workspace.previous_tab() {
                    self.activate_tab(tab_id, window, cx);
                }
            }
            AppCommand::Paste => {
                if let Some(tab_id) = self.workspace.active_tab_id()
                    && let Some(runtime) = self.runtimes.get_mut(&tab_id)
                {
                    runtime
                        .terminal
                        .update(cx, |view, cx| view.paste_clipboard(window, cx));
                }
            }
        }
    }

    pub(crate) fn run_acceptance_action(
        &mut self,
        action: &TabAcceptanceAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            TabAcceptanceAction::NewTab => {
                self.dispatch_command(AppCommand::NewTab, None, window, cx);
            }
            TabAcceptanceAction::NextTab => {
                self.dispatch_command(AppCommand::NextTab, None, window, cx);
            }
            TabAcceptanceAction::PreviousTab => {
                self.dispatch_command(AppCommand::PreviousTab, None, window, cx);
            }
            TabAcceptanceAction::Paste => {
                if let Some(tab_id) = self.workspace.active_tab_id()
                    && let Some(tab) = self.workspace.tab_by_id(tab_id)
                {
                    eprintln!(
                        "TERMSTEAD_TAB_PASTE_TARGET tab_id={:?} pane_id={:?} session={}",
                        tab.id(),
                        tab.pane_id(),
                        tab.session_id(),
                    );
                }
                self.dispatch_command(AppCommand::Paste, None, window, cx);
            }
            TabAcceptanceAction::CloseActive => {
                self.dispatch_command(AppCommand::CloseTab, None, window, cx);
            }
            TabAcceptanceAction::CloseIndex(index) => {
                let tab_id = self.workspace.tab_ids().get(*index).copied();
                self.dispatch_command(AppCommand::CloseTab, tab_id, window, cx);
            }
            TabAcceptanceAction::Send { index, text } => {
                if let Some(tab) = self.workspace.tabs.get(*index) {
                    let _ = self
                        .worker
                        .send(tab.pane_id(), WorkerCommand::Text(text.clone()));
                }
            }
            TabAcceptanceAction::Wait(_)
            | TabAcceptanceAction::Dump(_)
            | TabAcceptanceAction::Exit => {}
        }
        eprintln!("TERMSTEAD_TAB_ACTION action={action:?}");
    }

    pub(crate) fn acceptance_dump(&self, label: &str, cx: &mut Context<Self>) {
        eprintln!(
            "TERMSTEAD_TAB_STATE label={label} tabs={} active_tab={:?} pending_tabs={} runtimes={}",
            self.workspace.tabs.len(),
            self.workspace.active_tab_id(),
            self.pending_tabs.len(),
            self.runtimes.len(),
        );
        for (index, tab) in self.workspace.tabs.iter().enumerate() {
            let Some(runtime) = self.runtimes.get(&tab.id()) else {
                eprintln!(
                    "TERMSTEAD_TAB index={index} tab_id={:?} pane_id={:?} session={} runtime=missing",
                    tab.id(),
                    tab.pane_id(),
                    tab.session_id(),
                );
                continue;
            };
            let view_state = runtime
                .terminal
                .read_with(cx, |view, _| view.acceptance_state());
            let (visible, revision, size) = view_state;
            let metrics: TabAcceptanceMetrics =
                self.benchmark.counters.pane_snapshot(runtime.pane_id);
            eprintln!(
                "TERMSTEAD_TAB index={index} tab_id={:?} pane_id={:?} session={} title={:?} visible={} revision={} columns={} rows={} paints={} row_rebuilds={} model_updates={} cursor_invalidations={} snapshot_requests={} delta_requests={} delta_responses={} snapshot_applications={} delta_applications={} ui_notifications={} ui_wakes={}",
                tab.id(),
                runtime.pane_id,
                runtime.session_id,
                tab.title(),
                visible,
                revision.0,
                size.columns,
                size.rows,
                metrics.terminal_canvas_paints,
                metrics.row_cache_rebuilds,
                metrics.model_updates,
                metrics.cursor_only_invalidations,
                metrics.snapshot_requests,
                metrics.ipc_delta_requests,
                metrics.ipc_delta_responses,
                metrics.snapshot_applications,
                metrics.delta_applications,
                metrics.ipc_ui_notifications,
                metrics.ui_pump_wakes,
            );
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let sample = key_sample(
            &event.keystroke.key,
            event.keystroke.modifiers,
            event.is_held,
        );
        let availability = self.command_availability();
        if CommandRouter::matching_command(&sample, availability).is_some() {
            self.consumed_key = Some(sample.key.to_ascii_lowercase());
            if let Some(command) = CommandRouter::command_for_key(&sample, availability) {
                self.dispatch_command(command, None, window, cx);
            }
            cx.stop_propagation();
        }
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.to_ascii_lowercase();
        if CommandRouter::release_is_consumed(&key)
            && self.consumed_key.as_deref() == Some(key.as_str())
        {
            self.consumed_key = None;
            cx.stop_propagation();
        }
    }

    fn command_availability(&self) -> CommandAvailability {
        CommandAvailability {
            has_active_tab: self.workspace.active_tab_id().is_some(),
            has_multiple_tabs: self.workspace.tab_ids().len() > 1,
        }
    }

    fn active_pane_id(&self) -> Option<PaneId> {
        self.workspace.active_tab().map(TabState::pane_id)
    }

    fn runtime_for_pane(&mut self, pane_id: PaneId) -> Option<&mut TabRuntime> {
        self.runtimes
            .values_mut()
            .find(|runtime| runtime.pane_id == pane_id)
    }

    pub(super) fn active_terminal_entity(&self) -> Option<Entity<TermsteadView>> {
        let tab_id = self.workspace.active_tab_id()?;
        self.runtimes.get(&tab_id).map(|runtime| {
            debug_assert_eq!(
                runtime.session_id,
                self.workspace
                    .tab_by_id(tab_id)
                    .expect("runtime has a model tab")
                    .session_id()
            );
            runtime.terminal.clone()
        })
    }

    fn render_tab_bar(&self, shell: Entity<Self>) -> impl IntoElement {
        let active = self.workspace.active_tab_id();
        let mut bar = div()
            .h(px(30.0))
            .w_full()
            .flex()
            .items_center()
            .bg(rgb(0x151b22))
            .text_size(px(13.0));
        for tab in &self.workspace.tabs {
            let tab_id = tab.id();
            let selected = active == Some(tab_id);
            let title = tab.title().to_owned();
            let shell_for_tab = shell.clone();
            let mut item = div()
                .id(SharedString::from(format!("tab-{}", tab_id.short())))
                .h(px(26.0))
                .flex()
                .items_center()
                .px(px(8.0))
                .on_click(move |_, window, cx| {
                    shell_for_tab.update(cx, |shell, cx| shell.activate_tab(tab_id, window, cx));
                });
            item = if selected {
                item.bg(rgb(0x273241)).text_color(rgb(0xf1f5f9))
            } else {
                item.text_color(rgb(0xa8b3c2))
            };
            let close_shell = shell.clone();
            let close = div()
                .id(SharedString::from(format!("tab-close-{}", tab_id.short())))
                .px(px(4.0))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    close_shell.update(cx, |shell, cx| {
                        shell.dispatch_command(AppCommand::CloseTab, Some(tab_id), window, cx);
                    });
                })
                .child("×");
            item = item.child(div().flex_1().child(title)).child(close);
            bar = bar.child(item);
        }
        let new_shell = shell.clone();
        bar.child(
            div()
                .id("new-tab")
                .h(px(26.0))
                .px(px(9.0))
                .flex()
                .items_center()
                .text_color(rgb(0xcbd5e1))
                .on_click(move |_, window, cx| {
                    new_shell.update(cx, |shell, cx| {
                        shell.dispatch_command(AppCommand::NewTab, None, window, cx);
                    });
                })
                .child("+")
                .into_any_element(),
        )
    }
}

impl Render for WindowShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = cx.entity();
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .capture_key_down(cx.listener(Self::on_key_down))
            .capture_key_up(cx.listener(Self::on_key_up))
            .child(self.render_tab_bar(shell));
        if let Some(terminal) = self.active_terminal_entity() {
            root = root.child(div().flex_1().size_full().child(terminal));
        } else {
            let message = self
                .status
                .as_deref()
                .unwrap_or("No terminal open — press Ctrl+Shift+T or click +");
            root = root.child(
                div()
                    .flex_1()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(0x0f141a))
                    .text_color(rgb(0xa8b3c2))
                    .child(message.to_owned()),
            );
        }
        root
    }
}

fn update_pane_id(update: &WorkerUpdate) -> Option<PaneId> {
    match update {
        WorkerUpdate::Snapshot { pane_id, .. }
        | WorkerUpdate::Deltas { pane_id, .. }
        | WorkerUpdate::Error { pane_id, .. } => Some(*pane_id),
        WorkerUpdate::Disconnected { pane_id, .. } => *pane_id,
        WorkerUpdate::BindingReady { pane_id, .. }
        | WorkerUpdate::Title { pane_id, .. }
        | WorkerUpdate::BindingFailed { pane_id, .. } => Some(*pane_id),
    }
}

fn tab_title(title: &str, session_id: SessionId) -> String {
    if title.trim().is_empty() {
        let short = session_id.to_string();
        short[..short.len().min(8)].to_owned()
    } else {
        title.chars().take(32).collect()
    }
}

fn key_sample(key: &str, modifiers: gpui::Modifiers, held: bool) -> KeySample {
    KeySample {
        key: key.to_owned(),
        modifiers: ModifierSet {
            control: modifiers.control,
            shift: modifiers.shift,
            alt: modifiers.alt,
            platform: modifiers.platform,
            function: modifiers.function,
        },
        held,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_title_prefers_terminal_title_and_falls_back_to_session_identity() {
        let session = SessionId([0xab; 16]);
        assert_eq!(tab_title("bash", session), "bash");
        assert_eq!(tab_title("", session), "abababab");
        assert_eq!(tab_title("   ", session), "abababab");
    }

    #[test]
    fn disconnected_updates_can_be_global_without_inventing_a_pane_identity() {
        let update = WorkerUpdate::Disconnected {
            pane_id: None,
            error: "closed".to_owned(),
        };
        assert_eq!(update_pane_id(&update), None);
    }
}
